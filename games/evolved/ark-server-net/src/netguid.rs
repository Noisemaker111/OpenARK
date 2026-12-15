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

    /// Allocates a new dynamic NetGUID for a server-spawned actor or subobject.
    pub fn assign_dynamic(&mut self, outer: NetworkGuid, name: impl Into<String>) -> NetworkGuid {
        let guid = NetworkGuid(self.next_dynamic);
        self.next_dynamic = self.next_dynamic.wrapping_add(2);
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

/// Per-connection NetGUID export & ACK state (`UPackageMapClient`).
#[derive(Clone, Debug, Default)]
pub struct PackageMapClient {
    /// GUIDs confirmed ACKed by this remote peer (need not re-export full path).
    acked_guids: HashSet<NetworkGuid>,
    /// GUIDs exported inside bunches not yet flushed to a packet.
    pending_bunch_exports: Vec<NetworkGuid>,
    /// GUIDs exported in each sent `packet_id`, awaiting ACK or NAK.
    in_flight: HashMap<i32, Vec<NetworkGuid>>,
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

    /// Serializes an object reference (`UPackageMapClient::InternalWriteObject`, `0x02615a30`).
    /// Recursively exports the `outer` chain and `path_name` if `guid` is not yet ACKed.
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
