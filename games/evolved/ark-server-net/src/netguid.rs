//! UE 4.5 / ARK `FNetworkGUID`, `FNetGUIDCache`, and per-connection `UPackageMapClient`.
//!
//! Verified against `ShooterGameServer.pdb` (`UPackageMapClient::InternalWriteObject`, `0x02615a30`):
//! - `FNetworkGUID` (`u32`):
//!   - `0` = invalid / null object reference
//!   - `1` = default static root
//!   - odd non-zero (`value & 1 == 1`) = static (stably named map actor / cooked asset / package)
//!   - even non-zero (`value & 1 == 0`) = dynamic (server-spawned actor or subobject)
//! - Wire layout of `InternalWriteObject`:
//!   1. `u32` `NetGUID` (`0x02615b08`)
//!   2. If `NetGUID != 0`:
//!      - `u8 ExportFlags`: bit 0 (`0x01`) = `bHasPath`, bit 1 (`0x02`) = `bNoLoad`
//!      - If `bHasPath`:
//!        - Recursively serialize `Outer` (`InternalWriteObject`)
//!        - `FString PathName` (object's own name relative to `Outer`)
//!        - If top-level static package (`is_static && outer == 0`): `FGuid PackageGuid` (16 bytes)
//! - Export ACK tracking: each connection keeps `acked_guids` and `in_flight_by_packet`.
//!   When a packet is ACKed, exported GUIDs move to `acked_guids` so future references send only
//!   5 bytes (`NetGUID` + `flags=0`). If a packet is NAKed, those GUIDs remain unacked and are
//!   re-exported on the next send.

use crate::bitstream::{BitReader, BitWriter, Guid};
use std::collections::{HashMap, HashSet};

/// UE 4.5 `FNetworkGUID` (`u32`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetworkGuid(pub u32);

impl NetworkGuid {
    pub const INVALID: NetworkGuid = NetworkGuid(0);
    pub const DEFAULT: NetworkGuid = NetworkGuid(1);

    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }

    pub const fn is_default(self) -> bool {
        self.0 == 1
    }

    pub const fn is_static(self) -> bool {
        self.0 > 1 && (self.0 & 1) == 1
    }

    pub const fn is_dynamic(self) -> bool {
        self.0 > 1 && (self.0 & 1) == 0
    }
}

/// Export flags byte written by `UPackageMapClient::InternalWriteObject` (`0x02615bd6`).
const FLAG_HAS_PATH: u8 = 0x01;
const FLAG_NO_LOAD: u8 = 0x02;

/// Metadata stored in [`NetGuidCache`] for one registered object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetGuidEntry {
    pub guid: NetworkGuid,
    pub outer: NetworkGuid,
    pub path_name: String,
    pub package_guid: Option<Guid>,
    pub no_load: bool,
}

/// Server-wide (or client-side mirror) `FNetGUIDCache`.
#[derive(Clone, Debug)]
pub struct NetGuidCache {
    next_static: u32,
    next_dynamic: u32,
    by_guid: HashMap<NetworkGuid, NetGuidEntry>,
    by_key: HashMap<(NetworkGuid, String), NetworkGuid>,
}

impl NetGuidCache {
    pub fn new() -> Self {
        Self {
            // Static GUIDs are odd starting at 3 (1 is reserved as DEFAULT).
            next_static: 3,
            // Dynamic GUIDs are even starting at 2.
            next_dynamic: 2,
            by_guid: HashMap::new(),
            by_key: HashMap::new(),
        }
    }

    /// Registers or retrieves a static (stably-named) object such as a package, Blueprint class,
    /// or map-placed actor.
    pub fn get_or_assign_static(
        &mut self,
        outer: NetworkGuid,
        path_name: impl Into<String>,
        package_guid: Option<Guid>,
    ) -> NetworkGuid {
        let name = path_name.into();
        if let Some(&existing) = self.by_key.get(&(outer, name.clone())) {
            return existing;
        }
        let guid = NetworkGuid(self.next_static);
        self.next_static = self.next_static.wrapping_add(2);
        let entry = NetGuidEntry {
            guid,
            outer,
            path_name: name.clone(),
            package_guid,
            no_load: false,
        };
        self.by_guid.insert(guid, entry);
        self.by_key.insert((outer, name), guid);
        guid
    }

    /// Convenience: registers a full slash-and-dot UE4 object path like
    /// `"/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C"` as a chain of
    /// static package -> object -> subobject NetGUIDs.
    pub fn register_static_path(&mut self, full_path: &str, package_guid: Guid) -> NetworkGuid {
        let (pkg, rest) = match full_path.split_once('.') {
            Some((p, r)) => (p, Some(r)),
            None => (full_path, None),
        };
        let mut cur = self.get_or_assign_static(NetworkGuid::INVALID, pkg, Some(package_guid));
        if let Some(rest) = rest {
            for part in rest.split(['.', ':']) {
                if !part.is_empty() {
                    cur = self.get_or_assign_static(cur, part, None);
                }
            }
        }
        cur
    }

    /// Registers a static UE 4.5 package, class, and class-default archetype (`Default__<Class>`)
    /// outer chain, returning `(package_guid, class_guid, archetype_guid)`.
    ///
    /// Example: `("/Script/ShooterGame", "ShooterGameState", pkg_guid)` registers:
    /// - package: `/Script/ShooterGame` (outer = 0, with 16-byte `package_guid`)
    /// - class:   `/Script/ShooterGame.ShooterGameState` (outer = package)
    /// - CDO:     `/Script/ShooterGame.Default__ShooterGameState` (outer = package)
    pub fn register_class_and_archetype(
        &mut self,
        package_path: &str,
        class_name: &str,
        package_guid: Guid,
    ) -> (NetworkGuid, NetworkGuid, NetworkGuid) {
        let pkg = self.get_or_assign_static(NetworkGuid::INVALID, package_path, Some(package_guid));
        let cls = self.get_or_assign_static(pkg, class_name, None);
        let cdo = self.get_or_assign_static(pkg, format!("Default__{class_name}"), None);
        (pkg, cls, cdo)
    }

    /// Reserve a dynamic reference for a server-only object. It shares the
    /// actor allocator but has no package path for the client to export.
    pub fn reserve_dynamic_reference(&mut self) -> NetworkGuid {
        let guid = NetworkGuid(self.next_dynamic);
        self.next_dynamic = self.next_dynamic.wrapping_add(2);
        guid
    }

    /// Allocates a new dynamic NetGUID for a server-spawned actor or subobject.
    pub fn assign_dynamic(&mut self, outer: NetworkGuid, name: impl Into<String>) -> NetworkGuid {
        let guid = self.reserve_dynamic_reference();
        let name = name.into();
        let entry = NetGuidEntry {
            guid,
            outer,
            path_name: name,
            package_guid: None,
            no_load: true,
        };
        self.by_guid.insert(guid, entry);
        guid
    }

    /// Dynamic `NetGUID` of a named default subobject of a dynamic actor (e.g. a placed
    /// structure's `StructureMesh` referenced as a movement base), assigned once per
    /// `(outer, name)` like `FNetGUIDCache::AssignNewNetGUID_Server`.
    pub fn get_or_assign_dynamic(&mut self, outer: NetworkGuid, name: impl Into<String>) -> NetworkGuid {
        let name = name.into();
        if let Some(&existing) = self.by_key.get(&(outer, name.clone())) {
            return existing;
        }
        let guid = self.assign_dynamic(outer, name.clone());
        self.by_key.insert((outer, name), guid);
        guid
    }

    /// Inserts an explicit GUID mapping received over the wire (client-side import).
    pub fn register_imported(&mut self, entry: NetGuidEntry) {
        self.by_key.insert((entry.outer, entry.path_name.clone()), entry.guid);
        self.by_guid.insert(entry.guid, entry);
    }

    pub fn get(&self, guid: NetworkGuid) -> Option<&NetGuidEntry> {
        self.by_guid.get(&guid)
    }

    /// Reconstructs the full UE4 path string for `guid` by walking its `outer` chain.
    pub fn full_path(&self, guid: NetworkGuid) -> Option<String> {
        let mut chain = Vec::new();
        let mut cur = guid;
        let mut guard = 0;
        while cur.is_valid() && guard < 16 {
            let entry = self.by_guid.get(&cur)?;
            chain.push(entry.path_name.as_str());
            cur = entry.outer;
            guard += 1;
        }
        chain.reverse();
        Some(chain.join("."))
    }

    pub fn len(&self) -> usize {
        self.by_guid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_guid.is_empty()
    }
}

impl Default for NetGuidCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Structural slice summary of a leading UE 4.5 `ReceiveNetGUIDBunch` export block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedExportBlock {
    pub generation: i32,
    pub entry_ranges: Vec<(usize, usize)>,
    pub body_start: usize,
}

/// Per-connection NetGUID export & ACK state (`UPackageMapClient`).
#[derive(Clone, Debug, Default)]
pub struct PackageMapClient {
    // RPC decoders opt in for the duration of a single call. DEFAULT references carry their
    // identity inline, so dropping the path makes the recording unreplayable.
    pub(crate) capture_inline: std::cell::RefCell<Option<Vec<Vec<u8>>>>,
    pub(crate) replay_inline: std::collections::VecDeque<Vec<u8>>,
    /// GUIDs confirmed ACKed by this remote peer (need not re-export full path).
    acked_guids: HashSet<NetworkGuid>,
    /// GUIDs exported inside bunches not yet flushed to a packet.
    pending_bunch_exports: Vec<NetworkGuid>,
    /// GUIDs exported in each sent `packet_id`, awaiting ACK or NAK.
    in_flight: HashMap<i32, Vec<NetworkGuid>>,
    /// Per-archetype `UPrimalItem::bUseItemStats` hints for passive `FItemNetInfo`
    /// decode (`ItemNetInfo::read_net_serialize`): the wire carries no presence bit
    /// for the eight stat values, so the generic property/RPC reader decides from
    /// the archetype GUID it just read. Populated by the caller (lead) from exported
    /// paths resolved against cooked CDOs; absence means `false` (legacy behavior).
    /// Instance state only — never shared between package maps.
    item_stats_hints: HashMap<NetworkGuid, bool>,
}

impl PackageMapClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_acked(&self, guid: NetworkGuid) -> bool {
        self.acked_guids.contains(&guid)
    }

    pub fn acked_count(&self) -> usize {
        self.acked_guids.len()
    }

    /// Marks `guid` as already known to the peer (e.g. via `NMT_NetGUIDAssign`).
    pub fn mark_acked(&mut self, guid: NetworkGuid) {
        self.acked_guids.insert(guid);
    }

    /// Records whether items whose archetype is `guid` carry the eight
    /// `UPrimalItem::bUseItemStats` stat values on the wire. The generic
    /// `FItemNetInfo` reader (`read_prop_value`) consults this hint after
    /// reading the archetype GUID; an unset GUID defaults to `false`.
    pub fn set_item_stats_hint(&mut self, guid: NetworkGuid, use_stats: bool) {
        self.item_stats_hints.insert(guid, use_stats);
    }

    /// The `bUseItemStats` hint recorded for `guid`, if any.
    pub(crate) fn item_stats_hint(&self, guid: NetworkGuid) -> Option<bool> {
        self.item_stats_hints.get(&guid).copied()
    }

    /// Takes the GUIDs exported while writing the current bunch (returns true if any were exported).
    pub fn take_bunch_exports(&mut self) -> Vec<NetworkGuid> {
        std::mem::take(&mut self.pending_bunch_exports)
    }

    /// Associates a bunch's exported GUIDs with the outgoing `packet_id` carrying it.
    pub fn record_packet_exports(&mut self, packet_id: i32, guids: Vec<NetworkGuid>) {
        if !guids.is_empty() {
            self.in_flight.entry(packet_id).or_default().extend(guids);
        }
    }

    /// Called when `packet_id` is ACKed: promotes its exported GUIDs to `acked_guids`.
    pub fn on_packet_acked(&mut self, packet_id: i32) {
        if let Some(guids) = self.in_flight.remove(&packet_id) {
            for g in guids {
                self.acked_guids.insert(g);
            }
        }
    }

    /// Called when `packet_id` is NAKed: drops in-flight tracking so GUIDs will be re-exported.
    pub fn on_packet_naked(&mut self, packet_id: i32) {
        self.in_flight.remove(&packet_id);
    }

    /// Records `guid` (if present in `cache` and not yet ACKed) to be exported in the current
    /// bunch's `ReceiveNetGUIDBunch` export header.
    pub fn queue_export(&mut self, guid: NetworkGuid, cache: &NetGuidCache) {
        if !guid.is_valid() || guid.is_default() || self.acked_guids.contains(&guid) {
            return;
        }
        if cache.get(guid).is_some() && !self.pending_bunch_exports.contains(&guid) {
            self.pending_bunch_exports.push(guid);
        }
    }

    /// Writes a bare 32-bit `FNetworkGUID` object reference (`UPackageMapClient::SerializeObject` /
    /// `InternalWriteObject` in non-exporting mode, `0x02615a30`) and queues `guid` for export in
    /// the bunch's leading `ReceiveNetGUIDBunch` block if not yet ACKed.
    pub fn write_object_ref(&mut self, w: &mut BitWriter, guid: NetworkGuid, cache: &NetGuidCache) {
        w.write_u32(guid.0);
        if guid.is_default() && let Some(path) = self.replay_inline.pop_front() {
            w.write_bits(&path, path.len() * 8);
            return;
        }
        self.queue_export(guid, cache);
    }

    /// Reads an object reference (`UPackageMapClient::InternalLoadObject` in non-exporting mode,
    /// `0x02615e20`): a raw `u32` NetGUID, plus when `guid == NetworkGuid::DEFAULT` (`1`, client
    /// inline static path reference such as `LandscapeHeightfieldCollisionComponent` in
    /// `ServerMove::ClientMovementBase`), recursively consumes `outer`, `path_name`, and the
    /// root package's 16-byte GUID.
    pub fn read_object_ref(&self, r: &mut BitReader<'_>) -> Result<NetworkGuid, String> {
        let mut start = r.clone();
        let guid = self.read_object_ref_depth(r, 0)?;
        if guid.is_default() && let Some(refs) = self.capture_inline.borrow_mut().as_mut() {
            start.read_u32()?;
            refs.push(start.read_bits(r.pos() - start.pos())?);
        }
        Ok(guid)
    }

    fn read_object_ref_depth(
        &self,
        r: &mut BitReader<'_>,
        depth: u32,
    ) -> Result<NetworkGuid, String> {
        if depth > 16 {
            return Err("read_object_ref recursion depth exceeded".into());
        }
        let guid = NetworkGuid(r.read_u32()?);
        if guid.is_default() {
            let outer = self.read_object_ref_depth(r, depth + 1)?;
            let _path_name = r.read_fstring()?;
            if !outer.is_valid() {
                let _pkg_guid = r.read_guid()?;
            }
        }
        Ok(guid)
    }

    /// Writes UE 4.5 / ARK's leading `ReceiveNetGUIDBunch` (`0x02616ae0`) export block for `guids`:
    /// `i32 NumGUIDsInBunch`, ARK's `i32 Generation`, followed by each entry encoded via
    /// `InternalWriteObject(..., exporting = true)` (recursively exporting unacked `Outer` chains).
    /// Returns all GUIDs (including outers) exported in this block for ACK/NAK tracking.
    pub fn write_export_block(
        &mut self,
        w: &mut BitWriter,
        guids: &[NetworkGuid],
        cache: &NetGuidCache,
        generation: i32,
    ) -> Vec<NetworkGuid> {
        let mut all_exported = Vec::new();
        w.write_i32(guids.len() as i32);
        w.write_i32(generation);
        for &guid in guids {
            self.write_export_entry(w, guid, cache, &mut all_exported);
        }
        all_exported
    }

    fn write_export_entry(
        &self,
        w: &mut BitWriter,
        guid: NetworkGuid,
        cache: &NetGuidCache,
        exported: &mut Vec<NetworkGuid>,
    ) {
        w.write_u32(guid.0);
        if !guid.is_valid() || guid.is_default() {
            return;
        }
        let entry = cache.get(guid);
        let should_export = !self.acked_guids.contains(&guid) && entry.is_some();
        let no_load = entry.is_some_and(|e| e.no_load) || guid.is_dynamic();
        let mut flags = 0u8;
        if should_export {
            flags |= FLAG_HAS_PATH;
        }
        if no_load {
            flags |= FLAG_NO_LOAD;
        }
        w.write_u8(flags);

        if should_export {
            let entry = entry.unwrap();
            self.write_export_entry(w, entry.outer, cache, exported);
            w.write_fstring(&entry.path_name);
            if guid.is_static() && !entry.outer.is_valid() {
                w.write_guid(entry.package_guid.unwrap_or(Guid::ZERO));
            }
            if !exported.contains(&guid) {
                exported.push(guid);
            }
        }
    }

    /// Reads UE 4.5 / ARK's leading `ReceiveNetGUIDBunch` (`0x02616ae0`) export block, importing
    /// every exported NetGUID and outer chain into `cache`.
    pub fn read_export_block(
        &mut self,
        r: &mut BitReader<'_>,
        cache: &mut NetGuidCache,
    ) -> Result<Vec<NetworkGuid>, String> {
        let count = r.read_i32()?;
        let _generation = r.read_i32()?;
        if !(0..=0x800).contains(&count) {
            return Err(format!("NetGUID export block count {count} out of range"));
        }
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            out.push(self.read_object(r, cache)?);
        }
        Ok(out)
    }

    /// Walks a leading `ReceiveNetGUIDBunch` export block without allocating cache entries,
    /// returning an [`InspectedExportBlock`] so `NetConnection` can split oversized export blocks
    /// across UE 4.5 partial bunches without cutting an entry mid-stream.
    pub fn inspect_export_block(
        data: &[u8],
        num_bits: usize,
    ) -> Result<InspectedExportBlock, String> {
        fn walk_entry(r: &mut BitReader<'_>, depth: u32) -> Result<NetworkGuid, String> {
            if depth > 16 {
                return Err("NetGUID export nesting exceeded 16".into());
            }
            let guid = NetworkGuid(r.read_u32()?);
            if !guid.is_valid() {
                return Ok(guid);
            }
            let has_path = if guid.is_default() {
                true
            } else {
                (r.read_u8()? & FLAG_HAS_PATH) != 0
            };
            if has_path {
                let outer = walk_entry(r, depth + 1)?;
                let _ = r.read_fstring()?;
                if guid.is_static() && !outer.is_valid() {
                    let _ = r.read_guid()?;
                }
            }
            Ok(guid)
        }
        let mut r = BitReader::new(data, num_bits)?;
        let count = r.read_i32()?;
        let generation = r.read_i32()?;
        if !(0..=0x800).contains(&count) {
            return Err(format!("NetGUID export block count {count} out of range"));
        }
        let mut entry_ranges = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let start = r.pos();
            let _ = walk_entry(&mut r, 0)?;
            let end = r.pos();
            entry_ranges.push((start, end));
        }
        Ok(InspectedExportBlock {
            generation,
            entry_ranges,
            body_start: r.pos(),
        })
    }

    /// Serializes an object reference in exporting mode (`UPackageMapClient::InternalWriteObject`,
    /// `0x02615a30`): recursively exports the `outer` chain and `path_name` if `guid` is not yet ACKed.
    /// Stock `UPackageMapClient::WriteObject`
    pub fn write_object(&mut self, w: &mut BitWriter, guid: NetworkGuid, cache: &NetGuidCache) {
        w.write_u32(guid.0);
        if !guid.is_valid() {
            return;
        }
        if guid.is_default() {
            // Default root GUID writes flag 0x01? No: `0x02615b5f` jumps past flag write for 1.
            return;
        }
        let entry = cache.get(guid);
        let should_export = !self.acked_guids.contains(&guid) && entry.is_some();
        let no_load = entry.is_some_and(|e| e.no_load) || guid.is_dynamic();
        let mut flags = 0u8;
        if should_export {
            flags |= FLAG_HAS_PATH;
        }
        if no_load {
            flags |= FLAG_NO_LOAD;
        }
        w.write_u8(flags);

        if should_export {
            let entry = entry.unwrap();
            self.write_object(w, entry.outer, cache);
            w.write_fstring(&entry.path_name);
            if guid.is_static() && !entry.outer.is_valid() {
                w.write_guid(entry.package_guid.unwrap_or(Guid::ZERO));
            }
            if !self.pending_bunch_exports.contains(&guid) {
                self.pending_bunch_exports.push(guid);
            }
        }
    }

    /// Deserializes an object reference (`UPackageMapClient::InternalLoadObject`), importing any
    /// newly exported GUID path chains into `cache`.
    pub fn read_object(
        &mut self,
        r: &mut BitReader<'_>,
        cache: &mut NetGuidCache,
    ) -> Result<NetworkGuid, String> {
        let guid = NetworkGuid(r.read_u32()?);
        if !guid.is_valid() || guid.is_default() {
            return Ok(guid);
        }
        let flags = r.read_u8()?;
        let has_path = (flags & FLAG_HAS_PATH) != 0;
        let no_load = (flags & FLAG_NO_LOAD) != 0;
        if has_path {
            let outer = self.read_object(r, cache)?;
            let path_name = r.read_fstring()?;
            let package_guid = if guid.is_static() && !outer.is_valid() {
                Some(r.read_guid()?)
            } else {
                None
            };
            cache.register_imported(NetGuidEntry {
                guid,
                outer,
                path_name,
                package_guid,
                no_load,
            });
            self.acked_guids.insert(guid);
        }
        Ok(guid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netguid_export_and_ack_elision_and_nak_reexport() {
        let mut server_cache = NetGuidCache::new();
        let dodo_class = server_cache.register_static_path(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
            Guid([0xAA, 0xBB, 0xCC, 0xDD]),
        );
        assert!(dodo_class.is_static());
        let dodo_actor = server_cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        assert!(dodo_actor.is_dynamic());

        let mut server_pm = PackageMapClient::new();
        let mut client_pm = PackageMapClient::new();
        let mut client_cache = NetGuidCache::new();

        // First write exports full outer chain + path.
        let mut w1 = BitWriter::new();
        server_pm.write_object(&mut w1, dodo_class, &server_cache);
        let exports1 = server_pm.take_bunch_exports();
        assert_eq!(exports1.len(), 2, "must export package + class");
        server_pm.record_packet_exports(1, exports1);
        let bits_with_export = w1.num_bits();

        // Simulate packet 1 lost (NAK) -> second write must still export full path!
        server_pm.on_packet_naked(1);
        let mut w2 = BitWriter::new();
        server_pm.write_object(&mut w2, dodo_class, &server_cache);
        assert_eq!(w2.num_bits(), bits_with_export);
        let exports2 = server_pm.take_bunch_exports();
        server_pm.record_packet_exports(2, exports2);

        // Client receives packet 2 and resolves full path.
        let mut r2 = BitReader::new(w2.as_bytes(), w2.num_bits()).unwrap();
        let got_guid = client_pm.read_object(&mut r2, &mut client_cache).unwrap();
        assert_eq!(got_guid, dodo_class);
        assert_eq!(
            client_cache.full_path(got_guid).as_deref(),
            Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C")
        );

        // Server receives ACK for packet 2 -> third write elides path (only 40 bits: u32 + flags u8).
        server_pm.on_packet_acked(2);
        let mut w3 = BitWriter::new();
        server_pm.write_object(&mut w3, dodo_class, &server_cache);
        assert_eq!(w3.num_bits(), 40);
        assert!(server_pm.take_bunch_exports().is_empty());
    }
}
