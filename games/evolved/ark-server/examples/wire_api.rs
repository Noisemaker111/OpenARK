//! Compare a recorded server's RPC numbers to the real startup tables.
//! No game, sockets, simulation, PDB or save loading. The tab-separated map
//! lists class/field registrations. It cannot prove that handlers have effects.
use ark_contracts::net_layout::{self, ClassCache, Dump};
use ark_server::net_bridge::{DINO_NETWORK_CLASS, dino_rpc_table, register_core_net_tables, weapon_network_class};
use ark_server_net::bitstream::{BitReader, BitWriter};
use ark_server_net::replayout::ClassNetCache;
use ark_server_net::server::{DedicatedNetServer, PLAYER_CONTROLLER_NETWORK_CLASS};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    process::ExitCode,
    time::Instant,
};

// UE's wrapped integer can take different numbers of bits for two fields
// of the same class. Round-trip the specific index in both directions.
fn compatible(id: u32, src: u32, dst: u32) -> bool {
    if id >= src || id >= dst {
        return false;
    }
    let mut out = BitWriter::new();
    out.write_int_wrapped(id, src);
    let Ok(mut input) = BitReader::new(out.as_bytes(), out.num_bits()) else {
        return false;
    };
    input.read_int_wrapped(dst) == Ok(id) && input.pos() == out.num_bits()
}

fn verdict(name: &str, id: u32, max: u32, rust: Option<&ClassNetCache>) -> &'static str {
    let Some(cache) = rust else { return "no-direct-table" };
    if cache.get_by_index(id).is_some_and(|other| other.name != name) {
        return "collision";
    }
    let Some(local) = cache.index_of(name) else {
        return "missing";
    };
    if local != id || cache.get_by_index(local).is_none() {
        return "renumbered";
    }
    if !compatible(id, max, cache.max_index()) || !compatible(id, cache.max_index(), max) {
        return "encoding";
    }
    "same-index"
}

// Match only spawn paths with a known runtime table. The reference's parent
// establishes family membership, never the table to use or the wire width.
fn spawned_table<'a>(c: &'a ClassCache, classes: &HashMap<&str, &'a ClassCache>) -> Option<&'static str> {
    let (package, short) = c.class.rsplit_once('.')?;
    if c.class == "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C" {
        return Some(PLAYER_CONTROLLER_NETWORK_CLASS);
    }
    if package.starts_with("/Game/PrimalEarth/CoreBlueprints/Weapons/") {
        if ark_server_net::stock_projectile_class(short).is_some() || short == "WeapFists_C" {
            return Some(weapon_network_class(package, short));
        }
        return None;
    }
    if !package.starts_with("/Game/") {
        return None;
    }
    let mut parent = c;
    for _ in 0..classes.len() {
        if parent.super_class == "/Script/ShooterGame.PrimalDinoCharacter" {
            return Some(dino_rpc_table(&c.class).unwrap_or(DINO_NETWORK_CLASS));
        }
        parent = classes.get(parent.super_class.as_str())?;
    }
    None
}

fn audit(dump: &Dump, tables: &HashMap<String, ClassNetCache>, filter: Option<&str>) -> Result<bool, String> {
    let mut classes = HashMap::new();
    let mut ambiguous = HashSet::new();
    let mut short_names = HashSet::new();
    for c in &dump.classes {
        if classes.insert(c.class.as_str(), c).is_some() {
            return Err(format!("duplicate class {}", c.class));
        }
        let short = c.class.rsplit('.').next().unwrap();
        if !short_names.insert(short) {
            ambiguous.insert(short);
        }
        if c.fields_base < 0
            || c.field_count < 0
            || c.fields_base.checked_add(c.field_count).is_none()
            || c.field_count as usize != c.fields.len()
            || c.fields
                .iter()
                .enumerate()
                .any(|(i, f)| f.index != c.fields_base + i as i32)
        {
            return Err(format!("invalid field sequence for {}", c.class));
        }
    }
    let mut counts = BTreeMap::new();
    let mut distinct = HashSet::new();
    println!("class\tdeclared_by\trpc\tstock_id\trust_id\trust_name_at_stock_id\tstock_max\trust_max\tstatus");
    for c in &dump.classes {
        let short = c.class.rsplit('.').next().unwrap();
        if filter.is_some_and(|f| f != short && f != c.class) {
            continue;
        }
        let inherited = ark_server_net::inherited_rpc::binding(&c.class);
        let binding = inherited.map(|(key, _)| key).or_else(|| spawned_table(c, &classes));
        let rust = (!ambiguous.contains(short)).then(|| tables.get(binding.unwrap_or(short))).flatten();
        let mut owner: &ClassCache = c;
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(&owner.class) {
                return Err(format!("class cycle at {}", owner.class));
            }
            for f in owner.fields.iter().filter(|f| f.rpc) {
                let id = f.index as u32;
                let status = verdict(&f.name, id, c.max_index() as u32 + 1, rust);
                let status = if status == "same-index" && inherited.is_some() {
                    "inherited-table"
                } else if status == "same-index" && binding.is_some_and(|key| key != short) {
                    "spawn-table"
                } else {
                    status
                };
                *counts.entry(status).or_insert(0usize) += 1;
                distinct.insert((&owner.class, &f.name));
                let local = rust
                    .and_then(|r| r.index_of(&f.name))
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let other = rust
                    .and_then(|r| r.get_by_index(id))
                    .map(|d| d.name.as_str())
                    .unwrap_or("");
                let max = rust.map(|r| r.max_field_index().to_string()).unwrap_or_default();
                println!(
                    "{}\t{}\t{}\t{id}\t{local}\t{other}\t{}\t{max}\t{status}",
                    c.class,
                    owner.class,
                    f.name,
                    c.max_index()
                );
            }
            if owner.fields_base == 0 {
                break;
            }
            let parent = classes
                .get(owner.super_class.as_str())
                .ok_or_else(|| format!("missing parent of {}", owner.class))?;
            if parent.max_index() != owner.fields_base {
                return Err(format!("broken parent range for {}", owner.class));
            }
            owner = parent;
        }
    }
    if counts.is_empty() {
        return Err("no RPCs in selection".into());
    }
    eprintln!(
        "{} distinct declarations, {} inherited table entries: {counts:?}",
        distinct.len(),
        counts.values().sum::<usize>()
    );
    Ok(counts.keys().all(|k| matches!(*k, "same-index" | "spawn-table" | "inherited-table")))
}

fn main() -> ExitCode {
    let t = Instant::now();
    let args: Vec<_> = env::args().skip(1).collect();
    if !(1..=2).contains(&args.len()) {
        eprintln!("wire_api <recorded net-layout.txt> [exact class]");
        return ExitCode::from(2);
    }
    let mut net = DedicatedNetServer::new(Default::default());
    register_core_net_tables(&mut net);
    let result = fs::read_to_string(&args[0])
        .map_err(|e| e.to_string())
        .and_then(|s| net_layout::parse(&s))
        .and_then(|dump| audit(&dump, &net.net_caches, args.get(1).map(String::as_str)));
    eprintln!("Offline RPC index check {:.1} ms", t.elapsed().as_secs_f64() * 1000.);
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_net::replayout::RpcFunctionDef;
    #[test]
    fn imported_mod_struct_roundtrips_in_child_order_and_rejects_missing_fields() {
        use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
        use ark_server_net::replayout::PropValue as V;
        let mut net = DedicatedNetServer::new(Default::default());
        register_core_net_tables(&mut net);
        let key = "/Game/Mods/StructuresPlusMod/_Buffs/Buff_StructuresPlus_GlobalBuff.Buff_StructuresPlus_GlobalBuff_C";
        let table = &net.net_caches[key];
        let name = "ClientPullResourceSearch";
        assert_eq!(table.index_of(name), Some(41));
        let mut cache = NetGuidCache::new();
        let mut pm = PackageMapClient::new();
        let mut fields = vec![V::Object(NetworkGuid::INVALID), V::Int32(9), V::Int32(4), V::Bool(true), V::Str("Bin".into())];
        let args = [V::Array(vec![V::Struct(fields.clone())])];
        let (_, out) = table.encode_rpc(name, &args, &mut pm, &cache).unwrap();
        let mut input = BitReader::new(out.as_bytes(), out.num_bits()).unwrap();
        let decoded = table.decode_rpc(&mut input, &mut pm, &mut cache).unwrap();
        assert_eq!(input.bits_left(), 0);
        assert_eq!(decoded.args, args);
        fields.pop();
        assert!(table.encode_rpc(name, &[V::Array(vec![V::Struct(fields)])], &mut pm, &cache).is_err());
        assert_eq!(net.net_caches["/Game/Maps/TheIslandSubMaps/TheIsland.TheIsland_C"].index_of("NetSetTekCaveDifficulty"), Some(32));
    }
    #[test]
    fn registered_inherited_tables_are_selected_by_real_archetypes() {
        use ark_server_net::bitstream::{Guid, Rotator, Vec3};
        let mut net = DedicatedNetServer::new(Default::default());
        register_core_net_tables(&mut net);
        let paths: Vec<_> = net.net_caches.keys().filter(|key| key.starts_with("/Game/") &&
            ark_server_net::inherited_rpc::binding(key).is_some()).cloned().collect();
        assert!(!paths.is_empty());
        for path in paths {
            let (package, name) = path.rsplit_once('.').unwrap();
            let (_, parent) = ark_server_net::inherited_rpc::binding(&path).unwrap();
            let (_, _, arch) = net.guid_cache.register_class_and_archetype(package, name, Guid::ZERO);
            let actor = net.spawn_actor(parent, arch, name, Vec3::ZERO, Rotator::ZERO).unwrap();
            assert_eq!(net.actors[&actor].rpc_table, Some(path.as_str()));
        }
        assert_eq!(net.net_caches["InstancedFoliageActor"].index_of("ActorPlaySound"), Some(0));
    }
    #[test]
    fn mod_gate_inherits_door_calls_but_encodes_the_full_blueprint_range() {
        use ark_server_net::bitstream::{Guid, Rotator, Vec3};
        let mut net = DedicatedNetServer::new(Default::default());
        register_core_net_tables(&mut net);
        let package = "/Game/Mods/StructuresPlusMod/Doors/Gates/Small/Wood/BP_Gate_Wood";
        let mut spawn = |pkg: &str| {
            let (_, _, arch) = net.guid_cache.register_class_and_archetype(pkg, "BP_Gate_Wood_C", Guid::ZERO);
            let actor = net.spawn_actor("PrimalStructureDoor", arch, "Gate", Vec3::ZERO, Rotator::ZERO).unwrap();
            net.actors[&actor].rpc_table
        };
        let key = spawn(package).expect("known mod gate");
        assert_eq!(spawn("/Game/Mods/Other/BP_Gate_Wood"), None);
        let table = &net.net_caches[key];
        assert_eq!(table.max_field_index(), 82);
        assert_eq!(table.index_of("NetGotoDoorState"), Some(77));
        assert!(table.get_by_index(78).is_none());
        let name = "MulticastDrawDebugLine";
        assert_eq!(verdict(name, 15, 83, Some(table)), "same-index");
        assert_eq!(verdict(name, 15, 83, net.net_caches.get("PrimalStructureDoor")), "encoding");
    }
    #[test]
    fn inherited_methods_use_the_species_width_without_guessing_new_slots() {
        let mut server = DedicatedNetServer::new(Default::default());
        register_core_net_tables(&mut server);
        let path = "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP.Default__Argent_Character_BP_C";
        let key = dino_rpc_table(path).unwrap();
        assert!(dino_rpc_table(&path.replace("PrimalEarth", "Mods/Other")).is_none());
        let table = &server.net_caches[key];
        assert_eq!(table.max_field_index(), 245);
        assert_eq!(verdict("ServerCallStayOne", 116, 246, Some(table)), "same-index");
        assert_eq!(verdict("ServerCallStayOne", 116, 246, server.net_caches.get(DINO_NETWORK_CLASS)), "encoding");
        assert_eq!(table.index_of("MulticastOnAttack"), Some(243));
        let trike = dino_rpc_table("/Game/PrimalEarth/Dinos/Trike/Trike_Character_BP.Trike_Character_BP_C").unwrap();
        let ram = server.net_caches[trike].get_by_index(248).unwrap();
        assert_eq!(ram.name, "ServerRequestRamEndEarly");
        assert_eq!(ram.params, vec![("HitSomething".into(), ark_server_net::replayout::PropType::Bool)]);
        assert!(server.net_caches[trike].get_by_index(244).is_none());
        assert_eq!(weapon_network_class("/Game/Mods/Other/WeapCrossbow", "WeapCrossbow_C"), "ShooterWeapon");
    }
    #[test]
    fn detect_a_valid_wrong_name_and_a_changed_bit_width() {
        let rpc = |name: &str| RpcFunctionDef {
            name: name.into(),
            params: vec![],
            flags: 0,
        };
        let c = ClassNetCache::with_stock_indices("Actor", 0, 7, vec![(2, rpc("Fire")), (3, rpc("Reload"))]);
        assert_eq!(verdict("Fire", 2, 8, Some(&c)), "same-index");
        assert_eq!(verdict("Fire", 3, 8, Some(&c)), "collision");
        assert_eq!(verdict("Fire", 2, 16, Some(&c)), "encoding");
        assert_eq!(verdict("Fire", 1, 8, Some(&c)), "renumbered");
        assert_eq!(verdict("Other", 1, 8, Some(&c)), "missing");
        assert_eq!(verdict("Fire", 2, 8, None), "no-direct-table");
        assert!(!compatible(3, 7, 8));
        assert!(compatible(2, 7, 8));
    }
}
