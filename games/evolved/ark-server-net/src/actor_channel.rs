//! UE 4.5 `UActorChannel`, `FClassNetCache`, content block framing, actor spawn header, and RPC
//! marshaling/dispatch.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UActorChannel::BeginContentBlock` (`0x024fd9c0`): 1-bit `bObject` (`1` = root actor, `0` =
//!   subobject GUID + `bStablyNamed`/`bIsActor` + optional class GUID), followed by content block
//!   payload length via `SerializeIntPacked`.
//! - `FRepLayout::WritePropertyHeader` (`0x02662aa0`): `FClassNetCache` field index via
//!   `WriteIntWrapped(field_index, max_index)`.
//! - `FRepLayout::SendPropertiesForRPC` (`0x02666540`) / `ReceivePropertiesForRPC` (`0x02666670`).

use std::collections::HashMap;

use crate::bitstream::{BitError, BitReader, BitWriter, Rotator, Vec3};
use crate::net_guid::{NetGuidCache, NetworkGuid, PackageMap};
use crate::packet::{Bunch, BunchHeader, ChannelType};
use crate::rep_layout::{RepLayout, RepShadowState, RepValue, ReplicationFlags, func_flags};

/// Direction and reliability of a UE 4.5 networked RPC (`UFunction::FunctionFlags`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcKind {
    Server,
    Client,
    Multicast,
}

/// Registered RPC signature inside a [`ClassNetCache`].
#[derive(Clone, Debug)]
pub struct RpcDescriptor {
    pub name: String,
    pub field_index: u32,
    pub kind: RpcKind,
    pub reliable: bool,
    pub validate: bool,
    pub params_layout: RepLayout,
}

/// `FClassNetCache`: maps a UE 4.5 class's RPC functions and properties to compact wire indices
/// (`WriteIntWrapped(field_index, max_index)`).
#[derive(Clone, Debug)]
pub struct ClassNetCache {
    pub class_name: String,
    pub prop_layout: RepLayout,
    rpcs: Vec<RpcDescriptor>,
    rpc_by_name: HashMap<String, usize>,
    rpc_by_field_index: HashMap<u32, usize>,
    next_field_index: u32,
}

impl ClassNetCache {
    pub fn new(class_name: impl Into<String>, prop_layout: RepLayout) -> Self {
        // Reserve field index 0 for the property block sentinel; RPCs start at 1.
        Self {
            class_name: class_name.into(),
            prop_layout,
            rpcs: Vec::new(),
            rpc_by_name: HashMap::new(),
            rpc_by_field_index: HashMap::new(),
            next_field_index: 1,
        }
    }

    /// Registers an RPC on this class and assigns its deterministic `FClassNetCache` field index.
    pub fn register_rpc(
        &mut self,
        name: impl Into<String>,
        kind: RpcKind,
        reliable: bool,
        validate: bool,
        params_layout: RepLayout,
    ) -> u32 {
        let name = name.into();
        let field_index = self.next_field_index;
        self.next_field_index += 1;
        let idx = self.rpcs.len();
        self.rpc_by_name.insert(name.clone(), idx);
        self.rpc_by_field_index.insert(field_index, idx);
        self.rpcs.push(RpcDescriptor { name, field_index, kind, reliable, validate, params_layout });
        field_index
    }

    /// Helper for registering an RPC from UE 4.5 `UFunction::FunctionFlags`.
    pub fn register_rpc_from_flags(
        &mut self,
        name: impl Into<String>,
        flags: u32,
        params_layout: RepLayout,
    ) -> Option<u32> {
        if (flags & func_flags::NET) == 0 {
            return None;
        }
        let kind = if (flags & func_flags::NET_SERVER) != 0 {
            RpcKind::Server
        } else if (flags & func_flags::NET_MULTICAST) != 0 {
            RpcKind::Multicast
        } else {
            RpcKind::Client
        };
        let reliable = (flags & func_flags::NET_RELIABLE) != 0;
        let validate = (flags & func_flags::NET_VALIDATE) != 0;
        Some(self.register_rpc(name, kind, reliable, validate, params_layout))
    }

    /// Upper bound passed to `WriteIntWrapped(field_index, max_index)`.
    pub fn max_index(&self) -> u32 {
        self.next_field_index.max(2)
    }

    pub fn rpc_by_name(&self, name: &str) -> Option<&RpcDescriptor> {
        self.rpc_by_name.get(name).map(|&i| &self.rpcs[i])
    }

    pub fn rpc_by_field_index(&self, field_index: u32) -> Option<&RpcDescriptor> {
        self.rpc_by_field_index.get(&field_index).map(|&i| &self.rpcs[i])
    }
}

/// Initial actor spawn header written on an opening (`bOpen = true`) actor channel bunch
/// (`UPackageMapClient::SerializeNewActor`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActorSpawnHeader {
    pub actor_guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    pub location: Option<Vec3>,
    pub rotation: Option<Rotator>,
    pub velocity: Option<Vec3>,
}

impl ActorSpawnHeader {
    pub fn write_to(&self, w: &mut BitWriter, pmap: &mut PackageMap, cache: &NetGuidCache) {
        pmap.write_object(w, cache, self.actor_guid);
        if self.actor_guid.is_dynamic() {
            pmap.write_object(w, cache, self.archetype_guid);
            w.write_bit(self.location.is_some());
            if let Some(loc) = self.location {
                w.write_packed_vector::<1, 20>(loc);
            }
            w.write_bit(self.rotation.is_some());
            if let Some(rot) = self.rotation {
                w.write_rotator_compressed(rot);
            }
            w.write_bit(self.velocity.is_some());
            if let Some(vel) = self.velocity {
                w.write_packed_vector::<1, 20>(vel);
            }
        }
    }

    pub fn read_from(
        r: &mut BitReader<'_>,
        pmap: &mut PackageMap,
        cache: &mut NetGuidCache,
    ) -> Result<Self, BitError> {
        let actor_guid = pmap.read_object(r, cache)?;
        if actor_guid.is_dynamic() {
            let archetype_guid = pmap.read_object(r, cache)?;
            let location = if r.read_bit()? { Some(r.read_packed_vector::<1, 20>()?) } else { None };
            let rotation = if r.read_bit()? { Some(r.read_rotator_compressed()?) } else { None };
            let velocity = if r.read_bit()? { Some(r.read_packed_vector::<1, 20>()?) } else { None };
            Ok(Self { actor_guid, archetype_guid, location, rotation, velocity })
        } else {
            Ok(Self {
                actor_guid,
                archetype_guid: NetworkGuid::INVALID,
                location: None,
                rotation: None,
                velocity: None,
            })
        }
    }
}

/// Content block target matching `UActorChannel::BeginContentBlock` (`0x024fd9c0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentBlockTarget {
    /// Root actor of this channel (`bObject = 1`).
    RootActor,
    /// Replicated subobject (`bObject = 0`, subobject GUID, stably-named vs dynamic class GUID).
    SubObject {
        guid: NetworkGuid,
        stably_named: bool,
        class_guid: NetworkGuid,
    },
    /// Subobject delete marker (`WriteContentBlockForSubObjectDelete` `0x024fdc60`).
    DeleteSubObject(NetworkGuid),
}

/// Content block tag distinguishing property replication from RPC invocation inside a block.
const BLOCK_TAG_PROPERTIES: u32 = 0;

/// One decoded content block event from an actor channel bunch.
#[derive(Clone, Debug, PartialEq)]
pub enum ActorBunchEvent {
    Spawn(ActorSpawnHeader),
    PropertiesUpdated {
        target: ContentBlockTarget,
        rep_notifies: Vec<String>,
    },
    RpcReceived {
        target: ContentBlockTarget,
        func_name: String,
        field_index: u32,
        params: Vec<RepValue>,
    },
    SubObjectDeleted(NetworkGuid),
}

/// Writes a content block header + packed payload bit length + payload bits.
pub fn write_content_block(
    w: &mut BitWriter,
    target: &ContentBlockTarget,
    payload: &BitWriter,
    pmap: &mut PackageMap,
    cache: &NetGuidCache,
) {
    match target {
        ContentBlockTarget::RootActor => {
            w.write_bit(true); // bObject = true (root actor)
            w.write_bit(false); // bOutHasRepLayout / delete flag = false
        }
        ContentBlockTarget::SubObject { guid, stably_named, class_guid } => {
            w.write_bit(false); // bObject = false (subobject)
            pmap.write_object(w, cache, *guid);
            w.write_bit(false); // bIsDelete = false
            w.write_bit(*stably_named);
            if !*stably_named {
                pmap.write_object(w, cache, *class_guid);
            }
        }
        ContentBlockTarget::DeleteSubObject(guid) => {
            w.write_bit(false);
            pmap.write_object(w, cache, *guid);
            w.write_bit(true); // bIsDelete = true
            w.write_packed_u32(0);
            return;
        }
    }
    w.write_packed_u32(payload.num_bits() as u32);
    w.write_bits(payload.as_bytes(), payload.num_bits());
}

/// Reads a content block header and its isolated payload bits.
pub fn read_content_block(
    r: &mut BitReader<'_>,
    pmap: &mut PackageMap,
    cache: &mut NetGuidCache,
) -> Result<(ContentBlockTarget, Vec<u8>, usize), BitError> {
    let is_root = r.read_bit()?;
    let target = if is_root {
        let _flag = r.read_bit()?;
        ContentBlockTarget::RootActor
    } else {
        let guid = pmap.read_object(r, cache)?;
        let is_delete = r.read_bit()?;
        if is_delete {
            let _zero = r.read_packed_u32()?;
            return Ok((ContentBlockTarget::DeleteSubObject(guid), Vec::new(), 0));
        }
        let stably_named = r.read_bit()?;
        let class_guid = if stably_named {
            NetworkGuid::INVALID
        } else {
            pmap.read_object(r, cache)?
        };
        ContentBlockTarget::SubObject { guid, stably_named, class_guid }
    };
    let num_bits = r.read_packed_u32()? as usize;
    let data = r.read_bits(num_bits)?;
    Ok((target, data, num_bits))
}

/// Per-connection actor channel state (`UActorChannel`).
#[derive(Clone, Debug)]
pub struct ActorChannel {
    pub ch_index: u32,
    pub actor_guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    pub class_name: String,
    pub opened: bool,
    pub dormant: bool,
    pub shadow: RepShadowState,
}

impl ActorChannel {
    pub fn new(ch_index: u32, actor_guid: NetworkGuid, archetype_guid: NetworkGuid, class_cache: &ClassNetCache) -> Self {
        Self {
            ch_index,
            actor_guid,
            archetype_guid,
            class_name: class_cache.class_name.clone(),
            opened: false,
            dormant: false,
            shadow: class_cache.prop_layout.new_shadow_state(),
        }
    }

    /// Builds a property-replication bunch (including `ActorSpawnHeader` on the opening bunch).
    /// Returns `Ok(None)` if already opened and no properties changed.
    #[allow(clippy::too_many_arguments)]
    pub fn build_replicate_bunch(
        &mut self,
        class_cache: &ClassNetCache,
        current_props: &[RepValue],
        spawn_transform: (Option<Vec3>, Option<Rotator>, Option<Vec3>),
        flags: &ReplicationFlags,
        pmap: &mut PackageMap,
        cache: &NetGuidCache,
    ) -> Result<Option<(Bunch, Vec<usize>, Vec<NetworkGuid>)>, BitError> {
        let is_open = !self.opened;
        let mut eff_flags = *flags;
        eff_flags.is_initial = is_open;

        // Encode property payload first to see if anything changed.
        let mut prop_block = BitWriter::new();
        prop_block.write_int_wrapped(BLOCK_TAG_PROPERTIES, class_cache.max_index());
        let before_props = prop_block.num_bits();
        let changed = class_cache.prop_layout.send_properties(
            current_props,
            &mut self.shadow,
            &eff_flags,
            &mut prop_block,
            pmap,
            cache,
            false,
        )?;
        let has_prop_data = prop_block.num_bits() > before_props;

        if !is_open && !has_prop_data {
            return Ok(None);
        }

        let mut w = BitWriter::new();
        if is_open {
            let spawn = ActorSpawnHeader {
                actor_guid: self.actor_guid,
                archetype_guid: self.archetype_guid,
                location: spawn_transform.0,
                rotation: spawn_transform.1,
                velocity: spawn_transform.2,
            };
            spawn.write_to(&mut w, pmap, cache);
            self.opened = true;
        }
        if has_prop_data {
            write_content_block(&mut w, &ContentBlockTarget::RootActor, &prop_block, pmap, cache);
        }

        let exported_guids = pmap.take_bunch_exports();
        let bunch = Bunch::from_writer(
            BunchHeader {
                ch_index: self.ch_index,
                ch_type: ChannelType::Actor,
                ch_sequence: 0,
                is_open,
                is_close: false,
                is_dormant: false,
                is_reliable: is_open, // UE 4.5: initial spawn bunch is reliable; subsequent property deltas are unreliable (re-sent via shadow NACK)
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: !exported_guids.is_empty(),
                has_must_be_mapped_guids: false,
            },
            w,
        );
        Ok(Some((bunch, changed, exported_guids)))
    }

    /// Builds an RPC bunch (reliable or unreliable) for `func_name` on this actor channel.
    pub fn build_rpc_bunch(
        &self,
        class_cache: &ClassNetCache,
        func_name: &str,
        params: &[RepValue],
        pmap: &mut PackageMap,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), BitError> {
        let desc = class_cache
            .rpc_by_name(func_name)
            .ok_or_else(|| BitError::InvalidData(format!("unknown RPC '{func_name}' on {}", class_cache.class_name)))?;

        let mut payload = BitWriter::new();
        payload.write_int_wrapped(desc.field_index, class_cache.max_index());
        desc.params_layout.send_rpc_params(params, &mut payload, pmap, cache)?;

        let mut w = BitWriter::new();
        write_content_block(&mut w, &ContentBlockTarget::RootActor, &payload, pmap, cache);

        let exported_guids = pmap.take_bunch_exports();
        let bunch = Bunch::from_writer(
            BunchHeader {
                ch_index: self.ch_index,
                ch_type: ChannelType::Actor,
                ch_sequence: 0,
                is_open: false,
                is_close: false,
                is_dormant: false,
                is_reliable: desc.reliable,
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: !exported_guids.is_empty(),
                has_must_be_mapped_guids: false,
            },
            w,
        );
        Ok((bunch, exported_guids))
    }

    /// Builds a channel close or dormancy bunch.
    pub fn build_close_bunch(&mut self, dormant: bool) -> Bunch {
        self.dormant = dormant;
        Bunch::from_writer(
            BunchHeader {
                ch_index: self.ch_index,
                ch_type: ChannelType::Actor,
                ch_sequence: 0,
                is_open: false,
                is_close: true,
                is_dormant: dormant,
                is_reliable: true,
                is_partial: false,
                is_partial_initial: false,
                is_partial_final: false,
                has_guids: false,
                has_must_be_mapped_guids: false,
            },
            BitWriter::new(),
        )
    }
}

/// Decodes all spawn headers, property deltas, and RPC calls carried inside an incoming actor bunch.
pub fn process_actor_bunch(
    bunch: &Bunch,
    class_cache: &ClassNetCache,
    actor_props: &mut [RepValue],
    pmap: &mut PackageMap,
    cache: &mut NetGuidCache,
) -> Result<Vec<ActorBunchEvent>, BitError> {
    let mut r = bunch.reader()?;
    let mut events = Vec::new();

    if bunch.header.is_open {
        let spawn = ActorSpawnHeader::read_from(&mut r, pmap, cache)?;
        events.push(ActorBunchEvent::Spawn(spawn));
    }

    while !r.at_end() {
        let (target, block_data, block_bits) = read_content_block(&mut r, pmap, cache)?;
        if let ContentBlockTarget::DeleteSubObject(guid) = target {
            events.push(ActorBunchEvent::SubObjectDeleted(guid));
            continue;
        }
        if block_bits == 0 {
            continue;
        }
        let mut br = BitReader::new(&block_data, block_bits)?;
        let field_index = br.read_int(class_cache.max_index())?;
        if field_index == BLOCK_TAG_PROPERTIES {
            let rep_notifies = class_cache
                .prop_layout
                .receive_properties(actor_props, &mut br, pmap, cache)?;
            events.push(ActorBunchEvent::PropertiesUpdated { target, rep_notifies });
        } else {
            let desc = class_cache
                .rpc_by_field_index(field_index)
                .ok_or_else(|| BitError::InvalidData(format!("unknown RPC field index {field_index}")))?;
            let params = desc.params_layout.receive_rpc_params(&mut br, pmap, cache)?;
            events.push(ActorBunchEvent::RpcReceived {
                target,
                func_name: desc.name.clone(),
                field_index,
                params,
            });
        }
    }
    Ok(events)
}

/// Validates and dispatches incoming Server/Client/Multicast RPCs.
pub type RpcHandler = Box<dyn FnMut(u64, NetworkGuid, &[RepValue]) -> Result<(), String> + Send>;

#[derive(Default)]
pub struct RpcRouter {
    handlers: HashMap<(String, String), RpcHandler>,
    validators: HashMap<(String, String), Box<dyn Fn(u64, NetworkGuid, &[RepValue]) -> bool + Send>>,
}

impl RpcRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_handler(
        &mut self,
        class_name: impl Into<String>,
        func_name: impl Into<String>,
        handler: impl FnMut(u64, NetworkGuid, &[RepValue]) -> Result<(), String> + Send + 'static,
    ) {
        self.handlers.insert((class_name.into(), func_name.into()), Box::new(handler));
    }

    pub fn register_validator(
        &mut self,
        class_name: impl Into<String>,
        func_name: impl Into<String>,
        validator: impl Fn(u64, NetworkGuid, &[RepValue]) -> bool + Send + 'static,
    ) {
        self.validators.insert((class_name.into(), func_name.into()), Box::new(validator));
    }

    /// Dispatches an RPC call, checking ownership for `RpcKind::Server` and running any registered
    /// `FUNC_NetValidate` validator before executing the handler.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &mut self,
        class_cache: &ClassNetCache,
        conn_id: u64,
        actor_guid: NetworkGuid,
        actor_owner: Option<u64>,
        func_name: &str,
        params: &[RepValue],
    ) -> Result<(), String> {
        let desc = class_cache
            .rpc_by_name(func_name)
            .ok_or_else(|| format!("RPC {func_name} not in ClassNetCache {}", class_cache.class_name))?;
        if desc.kind == RpcKind::Server && actor_owner != Some(conn_id) {
            return Err(format!("connection {conn_id} is not owner of actor {actor_guid:?} for Server RPC {func_name}"));
        }
        let key = (class_cache.class_name.clone(), func_name.to_string());
        if desc.validate {
            if let Some(v) = self.validators.get(&key) {
                if !v(conn_id, actor_guid, params) {
                    return Err(format!("FUNC_NetValidate failed for {}::{func_name}", class_cache.class_name));
                }
            }
        }
        let handler = self
            .handlers
            .get_mut(&key)
            .ok_or_else(|| format!("no handler registered for {}::{func_name}", class_cache.class_name))?;
        handler(conn_id, actor_guid, params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rep_layout::{RepFieldSpec, RepPropertyType};

    #[test]
    fn actor_spawn_property_delta_and_rpc_round_trip_and_ownership_validation() {
        let prop_layout = RepLayout::new(
            "ShooterCharacter",
            vec![
                RepFieldSpec::simple("Health", RepPropertyType::Float).with_rep_notify("OnRep_Health"),
                RepFieldSpec::simple("TribeName", RepPropertyType::Str),
            ],
        );
        let mut class_cache = ClassNetCache::new("ShooterCharacter", prop_layout);
        class_cache.register_rpc(
            "ServerSendChatMessage",
            RpcKind::Server,
            true,
            true,
            RepLayout::new(
                "ServerSendChatMessage",
                vec![
                    RepFieldSpec::simple("Message", RepPropertyType::Str),
                    RepFieldSpec::simple("bGlobal", RepPropertyType::Bool),
                ],
            ),
        );
        class_cache.register_rpc(
            "ClientPlayHitMarker",
            RpcKind::Client,
            false,
            false,
            RepLayout::new("ClientPlayHitMarker", vec![RepFieldSpec::simple("Damage", RepPropertyType::Float)]),
        );

        let mut srv_cache = NetGuidCache::new();
        let arch = srv_cache.register_asset_path("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest.PlayerPawnTest_C", [1; 16]);
        let actor = srv_cache.assign_dynamic(NetworkGuid::INVALID, "PlayerPawnTest_C_0");
        let mut srv_pmap = PackageMap::new();
        let mut cli_cache = NetGuidCache::new();
        let mut cli_pmap = PackageMap::new();

        let mut ch = ActorChannel::new(2, actor, arch, &class_cache);
        let props = vec![RepValue::Float(100.0), RepValue::Str("AlphaTribe".into())];
        let flags = ReplicationFlags { is_initial: true, is_net_owner: true, ..Default::default() };

        // Opening bunch: spawns actor + replicates initial properties.
        let (open_bunch, changed, exports) = ch
            .build_replicate_bunch(
                &class_cache,
                &props,
                (Some(Vec3::new(100.0, 200.0, 300.0)), Some(Rotator::new(0.0, 90.0, 0.0)), None),
                &flags,
                &mut srv_pmap,
                &srv_cache,
            )
            .unwrap()
            .unwrap();
        assert!(open_bunch.header.is_open);
        assert!(open_bunch.header.is_reliable);
        assert_eq!(changed, vec![0, 1]);
        assert!(!exports.is_empty());

        let mut cli_props = class_cache.prop_layout.default_state();
        let events = process_actor_bunch(&open_bunch, &class_cache, &mut cli_props, &mut cli_pmap, &mut cli_cache).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], ActorBunchEvent::Spawn(s) if s.actor_guid == actor && s.archetype_guid == arch));
        assert!(matches!(&events[1], ActorBunchEvent::PropertiesUpdated { rep_notifies, .. } if rep_notifies == &["OnRep_Health"]));
        assert_eq!(cli_props, props);

        // Reliable Server RPC round-trip + ownership & validator checks.
        let rpc_params = vec![RepValue::Str("Hello Island!".into()), RepValue::Bool(true)];
        let (rpc_bunch, _) = ch
            .build_rpc_bunch(&class_cache, "ServerSendChatMessage", &rpc_params, &mut srv_pmap, &srv_cache)
            .unwrap();
        assert!(rpc_bunch.header.is_reliable);
        let rpc_events = process_actor_bunch(&rpc_bunch, &class_cache, &mut cli_props, &mut cli_pmap, &mut cli_cache).unwrap();
        let ActorBunchEvent::RpcReceived { func_name, params, .. } = &rpc_events[0] else { panic!() };
        assert_eq!(func_name, "ServerSendChatMessage");
        assert_eq!(params, &rpc_params);

        let mut router = RpcRouter::new();
        let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec_clone = received.clone();
        router.register_validator("ShooterCharacter", "ServerSendChatMessage", |_conn, _actor, args| {
            matches!(&args[0], RepValue::Str(s) if !s.is_empty() && s.len() <= 256)
        });
        router.register_handler("ShooterCharacter", "ServerSendChatMessage", move |_conn, _actor, args| {
            if let RepValue::Str(s) = &args[0] {
                rec_clone.lock().unwrap().push(s.clone());
            }
            Ok(())
        });

        // Wrong owner rejected.
        assert!(router.dispatch(&class_cache, 99, actor, Some(1), func_name, params).is_err());
        // Empty message rejected by validator.
        assert!(
            router
                .dispatch(&class_cache, 1, actor, Some(1), func_name, &[RepValue::Str(String::new()), RepValue::Bool(true)])
                .is_err()
        );
        // Valid owner + valid args dispatched!
        router.dispatch(&class_cache, 1, actor, Some(1), func_name, params).unwrap();
        assert_eq!(*received.lock().unwrap(), vec!["Hello Island!"]);
    }
}
