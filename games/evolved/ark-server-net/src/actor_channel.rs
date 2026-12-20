//! UE 4.5 `UActorChannel` framing: initial actor spawn (`SerializeNewActor`), leading
//! `ReceiveNetGUIDBunch` export blocks, content block headers (`WriteContentBlockHeader` /
//! `ReadContentBlockHeader`), property replication bunches, subobject replication, and RPC bunches.
//!
//! Verified against `ShooterGameServer.pdb` and `games/evolved/ark-net/src/actor.rs`:
//! - `UPackageMapClient::ReceiveNetGUIDBunch` (`0x02616ae0`): when `bHasGUIDs = 1`, the bunch
//!   begins with `i32 count`, ARK's `i32 generation`, and `count` exported NetGUID outer chains.
//! - `UActorChannel::ReceivedBunch` (`0x024fbf30`): when `bHasMustBeMappedGUIDs = 1`, reads
//!   `u16 count` followed by `u32` NetGUIDs.
//! - `UPackageMapClient::SerializeNewActor` (`0x02615530`): on `bOpen = 1`, writes actor `NetGUID`
//!   ref, then for dynamic actors: archetype `NetGUID` ref followed unconditionally by `Location`
//!   (`WritePackedVector<10, 24>`), `Rotation` (`FRotator::SerializeCompressedShort`), and
//!   `Velocity` (`WritePackedVector<10, 24>`).
//! - `UActorChannel::WriteContentBlockHeader` / `ReadContentBlockHeader` (`0x024fd870` / `0x024fde30`):
//!   - `bHasRepLayout` (1 bit: `1` = `FRepLayout` property delta, `0` = RPC)
//!   - `bIsActor` (1 bit: `1` = channel's root actor, `0` = subobject)
//!   - If `!bIsActor`: `subobject_guid` ref, `bStablyNamed` (1 bit); if stably named then 1-bit
//!     flag, else `subobject_class_guid` ref (`0` = deleted subobject, no payload follows).
//!   - `PayloadBits` (`SerializeIntPacked`) + `PayloadBits` of content.

use crate::bitstream::{BitReader, BitWriter, Rotator, Vec3, VectorQuantize};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{Bunch, ChannelType};
use crate::replayout::{
    ClassNetCache, DecodedRpc, PropValue, ReceivePropertiesResult, RepLayout, RepState,
    ReplicationFlags,
};

/// Initial spawn header written at the start of an actor channel's `bOpen` bunch
/// (`UPackageMapClient::SerializeNewActor`, `0x02615530`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActorSpawnHeader {
    pub actor_guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    pub location: Option<Vec3>,
    pub rotation: Option<Rotator>,
    pub scale: Option<Vec3>,
    pub velocity: Option<Vec3>,
    /// Trailing `APlayerController::NetPlayerIndex` (`u8`) written by
    /// `APlayerController::OnSerializeNewActor` (`0x14262ac70`) and consumed by
    /// `APlayerController::OnActorChannelOpen` (`0x14262ab90`) right after `SerializeNewActor`.
    pub net_player_index: Option<u8>,
}

impl ActorSpawnHeader {
    pub fn dynamic(actor_guid: NetworkGuid, archetype_guid: NetworkGuid, location: Vec3, rotation: Rotator) -> Self {
        Self {
            actor_guid,
            archetype_guid,
            location: Some(location),
            rotation: Some(rotation),
            scale: None,
            velocity: Some(Vec3::ZERO),
            net_player_index: None,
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
            net_player_index: None,
        }
    }

    /// Serializes matching UE 4.5 / ARK `UPackageMapClient::SerializeNewActor` (`0x02615530`)
    /// plus `AActor::OnSerializeNewActor` (e.g. `APlayerController::NetPlayerIndex` `u8`).
    pub fn write_to(&self, w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache) {
        pm.write_object_ref(w, self.actor_guid, cache);
        if self.actor_guid.is_dynamic() {
            pm.write_object_ref(w, self.archetype_guid, cache);
            w.write_packed_vec3(self.location.unwrap_or(Vec3::ZERO), VectorQuantize::Tenth);
            w.write_rotator_net(self.rotation.unwrap_or(Rotator::ZERO), true);
            w.write_packed_vec3(self.velocity.unwrap_or(Vec3::ZERO), VectorQuantize::Tenth);
        }
        if let Some(player_idx) = self.net_player_index {
            w.write_u8(player_idx);
        }
    }

    pub fn read_from(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<Self, String> {
        let actor_guid = pm.read_object_ref(r)?;
        if !actor_guid.is_dynamic() {
            return Ok(Self::stably_named(actor_guid));
        }
        let archetype_guid = pm.read_object_ref(r)?;
        let location = Some(r.read_packed_vec3(VectorQuantize::Tenth)?);
        let rotation = Some(r.read_rotator_net(true)?);
        let velocity = Some(r.read_packed_vec3(VectorQuantize::Tenth)?);
        let is_player_controller = cache
            .full_path(archetype_guid)
            .is_some_and(|p| p.contains("PlayerController"));
        let net_player_index = if is_player_controller {
            Some(r.read_u8()?)
        } else {
            None
        };
        Ok(Self {
            actor_guid,
            archetype_guid,
            location,
            rotation,
            scale: None,
            velocity,
            net_player_index,
        })
    }
}

/// Content block header (`UActorChannel::WriteContentBlockHeader`, `0x024fd870` /
/// `ReadContentBlockHeader`, `0x024fde30`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentBlockHeader {
    pub has_rep_layout: bool,
    pub is_actor: bool,
    pub target_guid: NetworkGuid,
    /// When `!is_actor`: `true` for a stably-named subobject (found by path), `false` for a
    /// dynamically created subobject replicated with its class `NetGUID`.
    pub stably_named: bool,
    /// When `!is_actor && stably_named`: trailing UE 4.5 flag bit (typically `false`).
    pub stable_flag: bool,
    /// When `!is_actor && !stably_named`: the subobject's class `NetGUID` (`INVALID` = deleted).
    pub subobject_class_guid: NetworkGuid,
}

impl ContentBlockHeader {
    pub fn actor(has_rep_layout: bool, actor_guid: NetworkGuid) -> Self {
        Self {
            has_rep_layout,
            is_actor: true,
            target_guid: actor_guid,
            stably_named: false,
            stable_flag: false,
            subobject_class_guid: NetworkGuid::INVALID,
        }
    }

    pub fn dynamic_subobject(
        has_rep_layout: bool,
        subobject_guid: NetworkGuid,
        class_guid: NetworkGuid,
    ) -> Self {
        Self {
            has_rep_layout,
            is_actor: false,
            target_guid: subobject_guid,
            stably_named: false,
            stable_flag: false,
            subobject_class_guid: class_guid,
        }
    }

    pub fn stable_subobject(
        has_rep_layout: bool,
        subobject_guid: NetworkGuid,
        flag: bool,
    ) -> Self {
        Self {
            has_rep_layout,
            is_actor: false,
            target_guid: subobject_guid,
            stably_named: true,
            stable_flag: flag,
            subobject_class_guid: NetworkGuid::INVALID,
        }
    }

    pub fn is_deleted_subobject(&self) -> bool {
        !self.is_actor && !self.stably_named && !self.subobject_class_guid.is_valid()
    }

    pub fn write_to(&self, w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache) {
        w.write_bit(self.has_rep_layout);
        w.write_bit(self.is_actor);
        if !self.is_actor {
            pm.write_object_ref(w, self.target_guid, cache);
            w.write_bit(self.stably_named);
            if self.stably_named {
                w.write_bit(self.stable_flag);
            } else {
                pm.write_object_ref(w, self.subobject_class_guid, cache);
            }
        }
    }

    /// Writes Client -> Server content block header (`UActorChannel::WriteContentBlockHeader`
    /// `0x1424fd870` with `IsServer() == false`): omits `bStablyNamed` and `subobject_class_guid`.
    pub fn write_to_server(&self, w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache) {
        w.write_bit(self.has_rep_layout);
        w.write_bit(self.is_actor);
        if !self.is_actor {
            pm.write_object_ref(w, self.target_guid, cache);
        }
    }

    /// Reads Client -> Server content block header (`UActorChannel::ReadContentBlockHeader`
    /// `0x1424fde30` with `IsServer() == true`): subobject headers carry only `target_guid`.
    pub fn read_from_client(
        r: &mut BitReader<'_>,
        actor_guid: NetworkGuid,
        pm: &mut PackageMapClient,
        _cache: &mut NetGuidCache,
    ) -> Result<Self, String> {
        let has_rep_layout = r.read_bit()?;
        let is_actor = r.read_bit()?;
        if is_actor {
            return Ok(Self::actor(has_rep_layout, actor_guid));
        }
        let target_guid = pm.read_object_ref(r)?;
        Ok(Self::stable_subobject(has_rep_layout, target_guid, false))
    }

    pub fn read_from(
        r: &mut BitReader<'_>,
        actor_guid: NetworkGuid,
        pm: &mut PackageMapClient,
        _cache: &mut NetGuidCache,
    ) -> Result<Self, String> {
        let has_rep_layout = r.read_bit()?;
        let is_actor = r.read_bit()?;
        if is_actor {
            return Ok(Self::actor(has_rep_layout, actor_guid));
        }
        let target_guid = pm.read_object_ref(r)?;
        let stably_named = r.read_bit()?;
        if stably_named {
            let stable_flag = r.read_bit()?;
            Ok(Self::stable_subobject(has_rep_layout, target_guid, stable_flag))
        } else {
            let subobject_class_guid = pm.read_object_ref(r)?;
            Ok(Self::dynamic_subobject(has_rep_layout, target_guid, subobject_class_guid))
        }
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
    pub exported_guids: Vec<NetworkGuid>,
    pub must_be_mapped_guids: Vec<NetworkGuid>,
    pub spawn: Option<ActorSpawnHeader>,
    pub blocks: Vec<ActorBunchBlock>,
}

/// Subobject replication descriptor passed to [`ActorChannel::replicate_actor_and_subobjects`].
pub struct SubobjectRepInput<'a> {
    pub guid: NetworkGuid,
    pub class_guid: NetworkGuid,
    pub stably_named: bool,
    pub layout: &'a RepLayout,
    pub live_values: &'a [PropValue],
    pub shadow: &'a mut RepState,
}

/// Wraps an encoded actor-channel bunch body with UE 4.5 / ARK's leading `ReceiveNetGUIDBunch`
/// export block whenever `pm` queued any unacked NetGUIDs during body encoding.
fn finalize_actor_bunch(
    ch_index: u32,
    reliable: bool,
    open: bool,
    body_bits: BitWriter,
    pm: &mut PackageMapClient,
    cache: &NetGuidCache,
) -> (Bunch, Vec<NetworkGuid>) {
    let raw_exports = pm.take_bunch_exports();
    if raw_exports.is_empty() {
        let mut bunch = Bunch::new(ch_index, ChannelType::Actor, reliable, body_bits);
        bunch.open = open;
        bunch.has_guids = false;
        return (bunch, Vec::new());
    }
    let mut full = BitWriter::with_bit_capacity(body_bits.num_bits() + raw_exports.len() * 256);
    let all_exported = pm.write_export_block(&mut full, &raw_exports, cache, 0);
    full.write_bitwriter(&body_bits);
    let mut bunch = Bunch::new(ch_index, ChannelType::Actor, reliable, full);
    bunch.open = open;
    bunch.has_guids = true;
    (bunch, all_exported)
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
    /// Last `ReplicatedActor::change_gen` diffed on this channel (`0` = never / forced dirty).
    pub last_replicated_gen: u64,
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
            last_replicated_gen: 0,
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
        self.replicate_actor_and_subobjects(spawn, layout, live_values, &mut [], flags, pm, cache)
    }

    /// Replicates actor spawn (on first open) + changed actor properties + any attached subobject
    /// property blocks (`UPrimalCharacterStatusComponent`, `UPrimalInventoryComponent`, etc.)
    /// into one UE 4.5 actor channel bunch with leading `ReceiveNetGUIDBunch` exports.
    #[allow(clippy::too_many_arguments)]
    pub fn replicate_actor_and_subobjects(
        &mut self,
        spawn: &ActorSpawnHeader,
        layout: &RepLayout,
        live_values: &[PropValue],
        subobjects: &mut [SubobjectRepInput<'_>],
        flags: ReplicationFlags,
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<Option<(Bunch, Vec<NetworkGuid>)>, String> {
        let is_open = !self.opened;
        let mut eff_flags = flags;
        eff_flags.net_initial = is_open;

        let mut bunch_bits = BitWriter::new();
        if is_open {
            spawn.write_to(&mut bunch_bits, pm, cache);
            // UPackageMapClient::SerializeNewActor writes these three values
            // into the channel's static buffer before comparing properties.
            // Keep flags and angular velocity from the archetype. Actors with
            // no gathered movement must not send a reset to the world origin.
            if spawn.actor_guid.is_dynamic()
                && let Some(i) = layout.property_index("ReplicatedMovement")
                && let Some(PropValue::RepMovement(live)) = live_values.get(i)
                && *live != Default::default()
                && let Some(PropValue::RepMovement(shadow)) = self.rep_state.values.get_mut(i)
            {
                shadow.location = spawn.location.unwrap_or_default();
                shadow.rotation = spawn.rotation.unwrap_or_default();
                shadow.linear_velocity = spawn.velocity.unwrap_or_default();
            }
        }

        let mut prop_bits = BitWriter::new();
        let actor_changed = layout.send_properties(
            &mut prop_bits,
            live_values,
            &mut self.rep_state,
            eff_flags,
            pm,
            cache,
        )?;
        if actor_changed > 0 {
            let hdr = ContentBlockHeader::actor(true, self.actor_guid);
            hdr.write_to(&mut bunch_bits, pm, cache);
            bunch_bits.write_int_packed(prop_bits.num_bits() as u32);
            bunch_bits.write_bitwriter(&prop_bits);
        }

        let mut sub_changed_total = 0usize;
        for sub in subobjects.iter_mut() {
            let mut sub_bits = BitWriter::new();
            let sub_changed = sub.layout.send_properties(
                &mut sub_bits,
                sub.live_values,
                sub.shadow,
                ReplicationFlags { dormant_structure: None, untameable_dino: false, ..eff_flags },
                pm,
                cache,
            )?;
            if sub_changed > 0 {
                sub_changed_total += sub_changed;
                let hdr = if sub.stably_named {
                    ContentBlockHeader::stable_subobject(true, sub.guid, false)
                } else {
                    ContentBlockHeader::dynamic_subobject(true, sub.guid, sub.class_guid)
                };
                hdr.write_to(&mut bunch_bits, pm, cache);
                bunch_bits.write_int_packed(sub_bits.num_bits() as u32);
                bunch_bits.write_bitwriter(&sub_bits);
            }
        }

        if !is_open && actor_changed == 0 && sub_changed_total == 0 {
            return Ok(None);
        }

        let (bunch, exports) =
            finalize_actor_bunch(self.ch_index, is_open, is_open, bunch_bits, pm, cache);
        self.opened = true;
        Ok(Some((bunch, exports)))
    }

    /// Replicates a stably-named subobject's changed properties on this actor channel.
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
        self.replicate_subobject_properties_with_class(
            subobject_guid,
            NetworkGuid::INVALID,
            true,
            layout,
            live_values,
            shadow,
            flags,
            pm,
            cache,
        )
    }

    /// Replicates a subobject's (e.g. `UPrimalCharacterStatusComponent` or
    /// `UPrimalInventoryComponent`) changed properties with explicit UE 4.5 `bStablyNamed` and
    /// `class_guid` header fields.
    #[allow(clippy::too_many_arguments)]
    pub fn replicate_subobject_properties_with_class(
        &self,
        subobject_guid: NetworkGuid,
        subobject_class_guid: NetworkGuid,
        stably_named: bool,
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
        let hdr = if stably_named {
            ContentBlockHeader::stable_subobject(true, subobject_guid, false)
        } else {
            ContentBlockHeader::dynamic_subobject(true, subobject_guid, subobject_class_guid)
        };
        hdr.write_to(&mut bunch_bits, pm, cache);
        bunch_bits.write_int_packed(prop_bits.num_bits() as u32);
        bunch_bits.write_bitwriter(&prop_bits);

        let (bunch, exports) =
            finalize_actor_bunch(self.ch_index, flags.net_initial, false, bunch_bits, pm, cache);
        Ok(Some((bunch, exports)))
    }

    /// Builds an actor channel bunch carrying one RPC invocation (`InternalProcessRemoteFunction`)
    /// targeting either the channel's root actor or a stably-named subobject.
    pub fn build_rpc_bunch(
        &self,
        net_cache: &ClassNetCache,
        target_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), String> {
        let is_actor = target_guid == self.actor_guid;
        let hdr = if is_actor {
            ContentBlockHeader::actor(false, target_guid)
        } else {
            ContentBlockHeader::stable_subobject(false, target_guid, false)
        };
        self.build_rpc_bunch_with_header(net_cache, hdr, func_name, args, pm, cache)
    }

    /// Builds an actor channel bunch carrying one RPC invocation targeting a dynamic subobject
    /// (such as `UCharacterMovementComponent::ServerMove` / `ClientAdjustPosition`) with its
    /// explicit subobject class `NetGUID`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_subobject_rpc_bunch(
        &self,
        net_cache: &ClassNetCache,
        subobject_guid: NetworkGuid,
        subobject_class_guid: NetworkGuid,
        stably_named: bool,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), String> {
        let hdr = if stably_named {
            ContentBlockHeader::stable_subobject(false, subobject_guid, false)
        } else {
            ContentBlockHeader::dynamic_subobject(false, subobject_guid, subobject_class_guid)
        };
        self.build_rpc_bunch_with_header(net_cache, hdr, func_name, args, pm, cache)
    }

    /// Builds a Client -> Server actor channel bunch carrying one RPC invocation targeting an
    /// attached subobject (`UActorChannel::WriteContentBlockHeader` with `IsServer() == false`,
    /// omitting `bStablyNamed` and `subobject_class_guid`).
    pub fn build_client_subobject_rpc_bunch(
        &self,
        net_cache: &ClassNetCache,
        subobject_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), String> {
        let hdr = ContentBlockHeader::stable_subobject(false, subobject_guid, false);
        let (reliable, rpc_bits) = net_cache.encode_rpc(func_name, args, pm, cache)?;
        let mut bunch_bits = BitWriter::new();
        hdr.write_to_server(&mut bunch_bits, pm, cache);
        bunch_bits.write_int_packed(rpc_bits.num_bits() as u32);
        bunch_bits.write_bitwriter(&rpc_bits);
        Ok(finalize_actor_bunch(self.ch_index, reliable, false, bunch_bits, pm, cache))
    }

    fn build_rpc_bunch_with_header(
        &self,
        net_cache: &ClassNetCache,
        hdr: ContentBlockHeader,
        func_name: &str,
        args: &[PropValue],
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<(Bunch, Vec<NetworkGuid>), String> {
        let (reliable, rpc_bits) = net_cache.encode_rpc(func_name, args, pm, cache)?;
        let mut bunch_bits = BitWriter::new();
        hdr.write_to(&mut bunch_bits, pm, cache);
        bunch_bits.write_int_packed(rpc_bits.num_bits() as u32);
        bunch_bits.write_bitwriter(&rpc_bits);

        let (bunch, exports) =
            finalize_actor_bunch(self.ch_index, reliable, false, bunch_bits, pm, cache);
        Ok((bunch, exports))
    }

    /// Decodes an incoming actor channel bunch (leading exports + spawn header + property deltas + RPCs).
    /// Stock `UActorChannel::ProcessBunch`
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

        if bunch.has_guids {
            out.exported_guids = pm.read_export_block(&mut r, cache)?;
        }
        if bunch.has_must_be_mapped_guids {
            let count = usize::from(r.read_u16()?);
            let mut list = Vec::with_capacity(count);
            for _ in 0..count {
                list.push(NetworkGuid(r.read_u32()?));
            }
            out.must_be_mapped_guids = list;
        }
        if bunch.open {
            let spawn = ActorSpawnHeader::read_from(&mut r, pm, cache)?;
            actor_guid = spawn.actor_guid;
            out.spawn = Some(spawn);
        }

        while r.bits_left() >= 2 {
            let hdr = ContentBlockHeader::read_from(&mut r, actor_guid, pm, cache)?;
            if hdr.is_deleted_subobject() {
                continue;
            }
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

    /// Decodes an incoming actor channel bunch where subobject content blocks may belong to
    /// different component classes (resolved via `subobject_resolver`).
    #[allow(clippy::too_many_arguments)]
    pub fn process_bunch_with_subobjects<F>(
        bunch: &Bunch,
        actor_guid_hint: NetworkGuid,
        actor_layout: &RepLayout,
        actor_net_cache: &ClassNetCache,
        actor_props: &mut [PropValue],
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
        mut resolve_subobject: F,
    ) -> Result<DecodedActorBunch, String>
    where
        F: FnMut(NetworkGuid, NetworkGuid) -> Option<(&'static RepLayout, &'static ClassNetCache)>,
    {
        let mut r = bunch.reader()?;
        let mut out = DecodedActorBunch::default();
        let mut actor_guid = actor_guid_hint;

        if bunch.has_guids {
            out.exported_guids = pm.read_export_block(&mut r, cache)?;
        }
        if bunch.has_must_be_mapped_guids {
            let count = usize::from(r.read_u16()?);
            let mut list = Vec::with_capacity(count);
            for _ in 0..count {
                list.push(NetworkGuid(r.read_u32()?));
            }
            out.must_be_mapped_guids = list;
        }
        if bunch.open {
            let spawn = ActorSpawnHeader::read_from(&mut r, pm, cache)?;
            actor_guid = spawn.actor_guid;
            out.spawn = Some(spawn);
        }

        while r.bits_left() >= 2 {
            let hdr = ContentBlockHeader::read_from(&mut r, actor_guid, pm, cache)?;
            if hdr.is_deleted_subobject() {
                continue;
            }
            let payload_bits = r.read_int_packed()? as usize;
            let payload_bytes = r.read_bits(payload_bits)?;
            let mut pr = BitReader::new(&payload_bytes, payload_bits)?;
            if hdr.is_actor {
                if hdr.has_rep_layout {
                    let res = actor_layout.receive_properties(&mut pr, actor_props, pm, cache)?;
                    out.blocks.push(ActorBunchBlock::Properties {
                        target_guid: hdr.target_guid,
                        result: res,
                    });
                } else {
                    let rpc = actor_net_cache.decode_rpc(&mut pr, pm, cache)?;
                    out.blocks.push(ActorBunchBlock::Rpc {
                        target_guid: hdr.target_guid,
                        rpc,
                    });
                }
            } else if let Some((sub_layout, sub_cache)) =
                resolve_subobject(hdr.target_guid, hdr.subobject_class_guid)
            {
                if hdr.has_rep_layout {
                    let mut sub_props = sub_layout.default_values();
                    let res = sub_layout.receive_properties(&mut pr, &mut sub_props, pm, cache)?;
                    out.blocks.push(ActorBunchBlock::Properties {
                        target_guid: hdr.target_guid,
                        result: res,
                    });
                } else {
                    let rpc = sub_cache.decode_rpc(&mut pr, pm, cache)?;
                    out.blocks.push(ActorBunchBlock::Rpc {
                        target_guid: hdr.target_guid,
                        rpc,
                    });
                }
            } else if hdr.has_rep_layout {
                let res = actor_layout.receive_properties(&mut pr, actor_props, pm, cache)?;
                out.blocks.push(ActorBunchBlock::Properties {
                    target_guid: hdr.target_guid,
                    result: res,
                });
            } else {
                let rpc = actor_net_cache.decode_rpc(&mut pr, pm, cache)?;
                out.blocks.push(ActorBunchBlock::Rpc {
                    target_guid: hdr.target_guid,
                    rpc,
                });
            }
        }
        Ok(out)
    }
}
