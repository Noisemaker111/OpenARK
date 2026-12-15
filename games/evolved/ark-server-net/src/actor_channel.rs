//! UE 4.5 `UActorChannel` framing: initial actor spawn (`SerializeNewActor`), content block
//! headers (`WriteContentBlockHeader` / `ReadContentBlockHeader`), property replication bunches,
//! subobject replication, and RPC bunches.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UActorChannel::ProcessBunch` (`0x024fc1d0`):
//!   - On an `open` bunch (`bOpen = 1`), begins with `SerializeNewActor`: actor `NetGUID`, then for
//!     dynamic actors: archetype `NetGUID` + conditional `Location` (`FVector_NetQuantize`),
//!     `Rotation` (`FRotator`), `Scale` (`FVector_NetQuantize`), `Velocity` (`FVector_NetQuantize`).
//!   - Followed by zero or more content blocks until end-of-bunch:
//!     - `bHasRepLayout` (1 bit: `1` = `FRepLayout` property delta, `0` = RPC)
//!     - `bIsActor` (1 bit: `1` = channel's root actor, `0` = subobject `NetGUID`)
//!     - `PayloadBits` (`SerializeIntPacked`) + `PayloadBits` of content.

use crate::bitstream::{BitReader, BitWriter, Rotator, Vec3, VectorQuantize};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{Bunch, ChannelType};
use crate::replayout::{
    ClassNetCache, DecodedRpc, PropValue, ReceivePropertiesResult, RepLayout, RepState,
    ReplicationFlags,
};

/// Initial spawn header written at the start of an actor channel's `bOpen` bunch
/// (`UPackageMapClient::SerializeNewActor`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActorSpawnHeader {
    pub actor_guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    pub location: Option<Vec3>,
    pub rotation: Option<Rotator>,
    pub scale: Option<Vec3>,
    pub velocity: Option<Vec3>,
}

impl ActorSpawnHeader {
    pub fn dynamic(actor_guid: NetworkGuid, archetype_guid: NetworkGuid, location: Vec3, rotation: Rotator) -> Self {
        Self {
            actor_guid,
            archetype_guid,
            location: Some(location),
            rotation: Some(rotation),
            scale: None,
            velocity: None,
        }
    }

    pub fn stably_named(actor_guid: NetworkGuid) -> Self {
        Self {
            actor_guid,
            archetype_guid: NetworkGuid::INVALID,
            location: None,
            rotation: None,
            scale: None,
            velocity: None,
        }
    }

    pub fn write_to(&self, w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache) {
        pm.write_object(w, self.actor_guid, cache);
        if self.actor_guid.is_dynamic() {
            pm.write_object(w, self.archetype_guid, cache);
            w.write_bit(self.location.is_some());
            if let Some(loc) = self.location {
                w.write_packed_vec3(loc, VectorQuantize::Whole);
            }
            w.write_bit(self.rotation.is_some());
            if let Some(rot) = self.rotation {
                w.write_rotator_net(rot, false);
            }
            w.write_bit(self.scale.is_some());
            if let Some(scale) = self.scale {
                w.write_packed_vec3(scale, VectorQuantize::Tenth);
            }
            w.write_bit(self.velocity.is_some());
            if let Some(vel) = self.velocity {
                w.write_packed_vec3(vel, VectorQuantize::Whole);
            }
        }
    }

    pub fn read_from(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<Self, String> {
        let actor_guid = pm.read_object(r, cache)?;
        if !actor_guid.is_dynamic() {
            return Ok(Self::stably_named(actor_guid));
        }
        let archetype_guid = pm.read_object(r, cache)?;
        let location = if r.read_bit()? {
            Some(r.read_packed_vec3(VectorQuantize::Whole)?)
        } else {
            None
        };
        let rotation = if r.read_bit()? {
            Some(r.read_rotator_net(false)?)
        } else {
            None
        };
        let scale = if r.read_bit()? {
            Some(r.read_packed_vec3(VectorQuantize::Tenth)?)
        } else {
            None
        };
        let velocity = if r.read_bit()? {
            Some(r.read_packed_vec3(VectorQuantize::Whole)?)
        } else {
            None
        };
        Ok(Self { actor_guid, archetype_guid, location, rotation, scale, velocity })
    }
}

/// Content block header (`UActorChannel::WriteContentBlockHeader`, `0x024fd870`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentBlockHeader {
    pub has_rep_layout: bool,
    pub is_actor: bool,
    pub target_guid: NetworkGuid,
}

impl ContentBlockHeader {
    pub fn write_to(&self, w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache) {
        w.write_bit(self.has_rep_layout);
        w.write_bit(self.is_actor);
        if !self.is_actor {
            pm.write_object(w, self.target_guid, cache);
        }
    }

    pub fn read_from(
        r: &mut BitReader<'_>,
        actor_guid: NetworkGuid,
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<Self, String> {
        let has_rep_layout = r.read_bit()?;
        let is_actor = r.read_bit()?;
        let target_guid = if is_actor {
            actor_guid
        } else {
            pm.read_object(r, cache)?
        };
        Ok(Self { has_rep_layout, is_actor, target_guid })
    }
}

/// Decoded content block inside an actor channel bunch.
#[derive(Clone, Debug)]
pub enum ActorBunchBlock {
    Properties {
        target_guid: NetworkGuid,
        result: ReceivePropertiesResult,
    },
    Rpc {
        target_guid: NetworkGuid,
        rpc: DecodedRpc,
    },
}

/// Result of decoding a complete actor channel bunch.
#[derive(Clone, Debug, Default)]
pub struct DecodedActorBunch {
    pub spawn: Option<ActorSpawnHeader>,
    pub blocks: Vec<ActorBunchBlock>,
}

/// Per-connection replication state for one actor channel (`UActorChannel`).
#[derive(Clone, Debug)]
pub struct ActorChannel {
    pub ch_index: u32,
    pub actor_guid: NetworkGuid,
    pub class_name: String,
    pub opened: bool,
    pub dormant: bool,
    pub rep_state: RepState,
}

impl ActorChannel {
    pub fn new(ch_index: u32, actor_guid: NetworkGuid, layout: &RepLayout) -> Self {
        Self {
            ch_index,
            actor_guid,
            class_name: layout.class_name.clone(),
            opened: false,
            dormant: false,
            rep_state: RepState::new(layout),
        }
    }

    /// Replicates actor spawn (on first open) + changed properties into a bunch.
    /// Returns `Ok(None)` when the channel is already open and no properties changed.
    #[allow(clippy::too_many_arguments)]
    pub fn replicate_properties(
        &mut self,
        spawn: &ActorSpawnHeader,
        layout: &RepLayout,
        live_values: &[PropValue],
        flags: ReplicationFlags,
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<Option<(Bunch, Vec<NetworkGuid>)>, String> {
        let is_open = !self.opened;
        let mut eff_flags = flags;
        eff_flags.net_initial = is_open;

        let mut prop_bits = BitWriter::new();
        let changed = layout.send_properties(
            &mut prop_bits,
            live_values,
            &mut self.rep_state,
            eff_flags,
            pm,
            cache,
        )?;

        if !is_open && changed == 0 {
            return Ok(None);
        }

        let mut bunch_bits = BitWriter::new();
        if is_open {
            spawn.write_to(&mut bunch_bits, pm, cache);
        }
        if changed > 0 {
            let hdr = ContentBlockHeader {
                has_rep_layout: true,
                is_actor: true,
                target_guid: self.actor_guid,
            };
            hdr.write_to(&mut bunch_bits, pm, cache);
            bunch_bits.write_int_packed(prop_bits.num_bits() as u32);
            bunch_bits.write_bitwriter(&prop_bits);
        }

        let exports = pm.take_bunch_exports();
        let mut bunch = Bunch::new(self.ch_index, ChannelType::Actor, is_open, bunch_bits);
        bunch.open = is_open;
        bunch.has_guids = !exports.is_empty();
        self.opened = true;
        Ok(Some((bunch, exports)))
    }

    /// Replicates a subobject's (e.g. `UPrimalInventoryComponent`) changed properties on this
    /// actor channel using a subobject content block (`bIsActor = false`, `target_guid = subobject_guid`).
    #[allow(clippy::too_many_arguments)]
    pub fn replicate_subobject_properties(
        &self,
        subobject_guid: NetworkGuid,
        layout: &RepLayout,
        live_values: &[PropValue],
        shadow: &mut RepState,
        flags: ReplicationFlags,
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<Option<(Bunch, Vec<NetworkGuid>)>, String> {
        let mut prop_bits = BitWriter::new();
        let changed = layout.send_properties(&mut prop_bits, live_values, shadow, flags, pm, cache)?;
        if changed == 0 {
            return Ok(None);
        }
        let mut bunch_bits = BitWriter::new();
        let hdr = ContentBlockHeader {
            has_rep_layout: true,
            is_actor: false,
            target_guid: subobject_guid,
        };
        hdr.write_to(&mut bunch_bits, pm, cache);
        bunch_bits.write_int_packed(prop_bits.num_bits() as u32);
        bunch_bits.write_bitwriter(&prop_bits);

        let exports = pm.take_bunch_exports();
        let mut bunch = Bunch::new(self.ch_index, ChannelType::Actor, flags.net_initial, bunch_bits);
        bunch.has_guids = !exports.is_empty();
        Ok(Some((bunch, exports)))
    }

    /// Builds an actor channel bunch carrying one RPC invocation (`InternalProcessRemoteFunction`).
    pub fn build_rpc_bunch(
        &self,
        net_cache: &ClassNetCache,
        target_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), String> {
        let (reliable, rpc_bits) = net_cache.encode_rpc(func_name, args, pm, cache)?;
        let mut bunch_bits = BitWriter::new();
        let hdr = ContentBlockHeader {
            has_rep_layout: false,
            is_actor: target_guid == self.actor_guid,
            target_guid,
        };
        hdr.write_to(&mut bunch_bits, pm, cache);
        bunch_bits.write_int_packed(rpc_bits.num_bits() as u32);
        bunch_bits.write_bitwriter(&rpc_bits);

        let exports = pm.take_bunch_exports();
        let mut bunch = Bunch::new(self.ch_index, ChannelType::Actor, reliable, bunch_bits);
        bunch.has_guids = !exports.is_empty();
        Ok((bunch, exports))
    }

    /// Decodes an incoming actor channel bunch (spawn header + property deltas + RPCs).
    pub fn process_bunch(
        bunch: &Bunch,
        actor_guid_hint: NetworkGuid,
        layout: &RepLayout,
        net_cache: &ClassNetCache,
        target_props: &mut [PropValue],
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<DecodedActorBunch, String> {
        let mut r = bunch.reader()?;
        let mut out = DecodedActorBunch::default();
        let mut actor_guid = actor_guid_hint;

        if bunch.open {
            let spawn = ActorSpawnHeader::read_from(&mut r, pm, cache)?;
            actor_guid = spawn.actor_guid;
            out.spawn = Some(spawn);
        }

        while r.bits_left() >= 2 {
            let hdr = ContentBlockHeader::read_from(&mut r, actor_guid, pm, cache)?;
            let payload_bits = r.read_int_packed()? as usize;
            let payload_bytes = r.read_bits(payload_bits)?;
            let mut pr = BitReader::new(&payload_bytes, payload_bits)?;
            if hdr.has_rep_layout {
                let res = layout.receive_properties(&mut pr, target_props, pm, cache)?;
                out.blocks.push(ActorBunchBlock::Properties {
                    target_guid: hdr.target_guid,
                    result: res,
                });
            } else {
                let rpc = net_cache.decode_rpc(&mut pr, pm, cache)?;
                out.blocks.push(ActorBunchBlock::Rpc {
                    target_guid: hdr.target_guid,
                    rpc,
                });
            }
        }
        Ok(out)
    }
}
