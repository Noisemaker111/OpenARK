//! UE 4.5 `FNetworkGUID`, `FNetGUIDCache`, and `UPackageMapClient` object path export/import.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `FNetworkGUID` size = 4 bytes (`u32 Value`), written as raw 4-byte LE `u32` in UE 4.5
//!   (`UPackageMapClient::InternalWriteObject` `0x02615b08 mov r8d, 4`).
//! - Static vs dynamic bit: bit 0 (`value & 1 == 1`) = static (asset/stably-named);
//!   even non-zero (`value & 1 == 0 && value != 0`) = dynamic (spawned actor/subobject);
//!   `0` = invalid/null; `1` = default/root.
//! - Export flags byte (`0x02615bd6`): bit 0 = `bHasPath`, bit 1 = `bNoLoad`.
//! - When `bHasPath` is set: recursively serializes Outer's `FNetworkGUID`, writes object name
//!   (`FString`), and for top-level static packages (`outer == 0`) writes the 16-byte package `FGuid`.

use std::collections::{HashMap, HashSet};

use crate::bitstream::{BitError, BitReader, BitWriter};

/// UE 4.5 32-bit network object identifier (`FNetworkGUID`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetworkGuid(pub u32);

impl NetworkGuid {
    pub const INVALID: Self = Self(0);
    pub const DEFAULT: Self = Self(1);

    pub fn is_valid(self) -> bool {
        self.0 > 0
    }

    pub fn is_default(self) -> bool {
        self.0 == 1
    }

    /// Odd GUIDs (>1) are static/stably-named objects; even non-zero GUIDs are dynamically spawned.
    pub fn is_static(self) -> bool {
        (self.0 & 1) == 1
    }

    pub fn is_dynamic(self) -> bool {
        self.0 > 0 && (self.0 & 1) == 0
    }
}

/// Export bit flags written after a non-zero `FNetworkGUID` in `UPackageMapClient::InternalWriteObject`.
pub const EXPORT_FLAG_HAS_PATH: u8 = 1 << 0;
pub const EXPORT_FLAG_NO_LOAD: u8 = 1 << 1;

/// Metadata stored in [`NetGuidCache`] for one registered object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetGuidEntry {
    pub guid: NetworkGuid,
    pub outer_guid: NetworkGuid,
    pub path_name: String,
    pub package_guid: Option<[u8; 16]>,
    pub no_load: bool,
}

/// Server-wide (or client-side) `FNetGUIDCache` mapping objects/paths <-> `FNetworkGUID`.
#[derive(Clone, Debug)]
pub struct NetGuidCache {
    next_static_id: u32,
    next_dynamic_id: u32,
    entries: HashMap<NetworkGuid, NetGuidEntry>,
    by_full_path: HashMap<String, NetworkGuid>,
}

impl Default for NetGuidCache {
    fn default() -> Self {
        Self::new()
    }
}

impl NetGuidCache {
    pub fn new() -> Self {
        Self {
            // Static IDs are odd starting at 3 (1 is reserved for Default).
            next_static_id: 3,
            // Dynamic IDs are even starting at 2 (0 is Invalid).
            next_dynamic_id: 2,
            entries: HashMap::new(),
            by_full_path: HashMap::new(),
        }
    }

    /// Registers or retrieves a static (stably-named / asset) object GUID, automatically registering
    /// its outer chain if provided.
    pub fn get_or_assign_static(
        &mut self,
        outer_guid: NetworkGuid,
        name: impl Into<String>,
        package_guid: Option<[u8; 16]>,
    ) -> NetworkGuid {
        let name = name.into();
        let full_key = self.build_full_path(outer_guid, &name);
        if let Some(&existing) = self.by_full_path.get(&full_key) {
            return existing;
        }
        let guid = NetworkGuid(self.next_static_id);
        self.next_static_id += 2;
        self.entries.insert(
            guid,
            NetGuidEntry { guid, outer_guid, path_name: name, package_guid, no_load: false },
        );
        self.by_full_path.insert(full_key, guid);
        guid
    }

    /// Registers a full hierarchical path such as `"/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C"`
    /// by splitting into package + object outer chain.
    pub fn register_asset_path(&mut self, full_path: &str, package_guid: [u8; 16]) -> NetworkGuid {
        if let Some(&existing) = self.by_full_path.get(full_path) {
            return existing;
        }
        if let Some((pkg_path, obj_rest)) = full_path.split_once('.') {
            let pkg_guid = self.get_or_assign_static(NetworkGuid::INVALID, pkg_path, Some(package_guid));
            let mut outer = pkg_guid;
            for seg in obj_rest.split(':').flat_map(|s| s.split('.')) {
                outer = self.get_or_assign_static(outer, seg, None);
            }
            self.by_full_path.insert(full_path.to_string(), outer);
            outer
        } else {
            self.get_or_assign_static(NetworkGuid::INVALID, full_path, Some(package_guid))
        }
    }

    /// Assigns a fresh dynamic GUID (even) for a spawned actor or dynamic subobject.
    pub fn assign_dynamic(&mut self, outer_guid: NetworkGuid, name: impl Into<String>) -> NetworkGuid {
        let guid = NetworkGuid(self.next_dynamic_id);
        self.next_dynamic_id += 2;
        let name = name.into();
        let full_key = self.build_full_path(outer_guid, &name);
        self.entries.insert(
            guid,
            NetGuidEntry { guid, outer_guid, path_name: name, package_guid: None, no_load: true },
        );
        self.by_full_path.insert(full_key, guid);
        guid
    }

    /// Inserts or updates an entry received over the wire (client-side import).
    pub fn register_remote(&mut self, entry: NetGuidEntry) {
        let full = self.build_full_path(entry.outer_guid, &entry.path_name);
        self.by_full_path.insert(full, entry.guid);
        self.entries.insert(entry.guid, entry);
    }

    pub fn get(&self, guid: NetworkGuid) -> Option<&NetGuidEntry> {
        self.entries.get(&guid)
    }

    pub fn find_by_path(&self, full_path: &str) -> Option<NetworkGuid> {
        self.by_full_path.get(full_path).copied()
    }

    /// Reconstructs the full dotted object path from the outer chain.
    pub fn full_path(&self, guid: NetworkGuid) -> Option<String> {
        let entry = self.entries.get(&guid)?;
        Some(self.build_full_path(entry.outer_guid, &entry.path_name))
    }

    fn build_full_path(&self, outer_guid: NetworkGuid, name: &str) -> String {
        if !outer_guid.is_valid() {
            return name.to_string();
        }
        if let Some(parent) = self.full_path(outer_guid) {
            format!("{parent}.{name}")
        } else {
            name.to_string()
        }
    }
}

/// Per-connection export state (`UPackageMapClient`), ensuring every referenced `FNetworkGUID`
/// exports its path until the client acknowledges a packet carrying that export.
#[derive(Clone, Debug, Default)]
pub struct PackageMap {
    /// GUIDs acknowledged by the remote peer (only bare 4-byte GUID needs to be written).
    acked_guids: HashSet<NetworkGuid>,
    /// GUIDs exported in in-flight packets, keyed by packet ID, awaiting ack or nack.
    in_flight_exports: HashMap<i32, Vec<NetworkGuid>>,
    /// GUIDs exported during the current bunch being written (flushed to `in_flight_exports` on send).
    current_bunch_exports: Vec<NetworkGuid>,
}

impl PackageMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_acked(&self, guid: NetworkGuid) -> bool {
        self.acked_guids.contains(&guid)
    }

    /// Returns and clears the GUIDs exported while constructing the current bunch.
    pub fn take_bunch_exports(&mut self) -> Vec<NetworkGuid> {
        std::mem::take(&mut self.current_bunch_exports)
    }

    /// Associates a bunch's exported GUIDs with the transmitted `packet_id`.
    pub fn track_exported_in_packet(&mut self, packet_id: i32, guids: Vec<NetworkGuid>) {
        if !guids.is_empty() {
            self.in_flight_exports.entry(packet_id).or_default().extend(guids);
        }
    }

    /// Marks all GUIDs exported in `packet_id` as permanently acknowledged by this connection.
    pub fn on_packet_acked(&mut self, packet_id: i32) {
        if let Some(guids) = self.in_flight_exports.remove(&packet_id) {
            self.acked_guids.extend(guids);
        }
    }

    /// Drops tracking for a lost packet so those GUIDs will be re-exported on the next write.
    pub fn on_packet_nacked(&mut self, packet_id: i32) {
        self.in_flight_exports.remove(&packet_id);
    }

    /// Writes an object reference matching `UPackageMapClient::InternalWriteObject` (`0x02615a30`):
    /// - 4-byte LE `FNetworkGUID`
    /// - If non-zero: 1-byte `ExportFlags` (`bHasPath | bNoLoad`)
    /// - If `bHasPath`: recursive outer `write_object`, `FString` object name, and optional 16-byte
    ///   package GUID for root static packages.
    pub fn write_object(&mut self, w: &mut BitWriter, cache: &NetGuidCache, guid: NetworkGuid) {
        w.write_u32(guid.0);
        if !guid.is_valid() {
            return;
        }
        let Some(entry) = cache.get(guid) else {
            // Unknown GUID: write flags = 0 (no path).
            w.write_u8(0);
            return;
        };

        let should_export = !self.acked_guids.contains(&guid) && !self.current_bunch_exports.contains(&guid);
        let mut flags = 0u8;
        if should_export {
            flags |= EXPORT_FLAG_HAS_PATH;
        }
        if entry.no_load {
            flags |= EXPORT_FLAG_NO_LOAD;
        }
        w.write_u8(flags);

        if should_export {
            self.current_bunch_exports.push(guid);
            // Recursively export outer chain.
            self.write_object(w, cache, entry.outer_guid);
            w.write_fstring(&entry.path_name);
            if guid.is_static() && !entry.outer_guid.is_valid() {
                let pkg_guid = entry.package_guid.unwrap_or([0u8; 16]);
                w.write_guid(&pkg_guid);
            }
        }
    }

    /// Reads an object reference written by [`PackageMap::write_object`], populating `cache`
    /// whenever an exported path is present.
    pub fn read_object(&mut self, r: &mut BitReader<'_>, cache: &mut NetGuidCache) -> Result<NetworkGuid, BitError> {
        let guid = NetworkGuid(r.read_u32()?);
        if !guid.is_valid() {
            return Ok(guid);
        }
        let flags = r.read_u8()?;
        let has_path = (flags & EXPORT_FLAG_HAS_PATH) != 0;
        let no_load = (flags & EXPORT_FLAG_NO_LOAD) != 0;

        if has_path {
            let outer_guid = self.read_object(r, cache)?;
            let path_name = r.read_fstring()?;
            let package_guid = if guid.is_static() && !outer_guid.is_valid() {
                Some(r.read_guid()?)
            } else {
                None
            };
            cache.register_remote(NetGuidEntry {
                guid,
                outer_guid,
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
    fn static_and_dynamic_net_guid_export_import_and_ack_dedup_work() {
        let mut srv_cache = NetGuidCache::new();
        let pkg_guid = [0x42u8; 16];
        let bp_guid = srv_cache.register_asset_path(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
            pkg_guid,
        );
        assert!(bp_guid.is_static());
        let actor_guid = srv_cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        assert!(actor_guid.is_dynamic());

        let mut srv_map = PackageMap::new();
        let mut cli_cache = NetGuidCache::new();
        let mut cli_map = PackageMap::new();

        // First write exports full outer chain + package GUID.
        let mut w1 = BitWriter::new();
        srv_map.write_object(&mut w1, &srv_cache, bp_guid);
        srv_map.write_object(&mut w1, &srv_cache, actor_guid);
        let exports1 = srv_map.take_bunch_exports();
        assert!(exports1.contains(&bp_guid));
        assert!(exports1.contains(&actor_guid));
        let first_bits = w1.num_bits();
        srv_map.track_exported_in_packet(10, exports1);

        let bytes1 = w1.into_bytes();
        let mut r1 = BitReader::new(&bytes1, first_bits).unwrap();
        assert_eq!(cli_map.read_object(&mut r1, &mut cli_cache).unwrap(), bp_guid);
        assert_eq!(cli_map.read_object(&mut r1, &mut cli_cache).unwrap(), actor_guid);
        assert!(r1.at_end());
        assert_eq!(
            cli_cache.full_path(bp_guid).as_deref(),
            Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C")
        );

        // Simulate NACK of packet 10: next write MUST re-export full path.
        srv_map.on_packet_nacked(10);
        let mut w_retry = BitWriter::new();
        srv_map.write_object(&mut w_retry, &srv_cache, bp_guid);
        assert!(w_retry.num_bits() > 40, "unacked GUID must re-export path");
        let exports_retry = srv_map.take_bunch_exports();
        srv_map.track_exported_in_packet(11, exports_retry);

        // Ack packet 11: subsequent writes send only 4-byte GUID + 1-byte flags (40 bits).
        srv_map.on_packet_acked(11);
        let mut w2 = BitWriter::new();
        srv_map.write_object(&mut w2, &srv_cache, bp_guid);
        assert_eq!(w2.num_bits(), 40);
        assert!(srv_map.take_bunch_exports().is_empty());

        let bytes2 = w2.into_bytes();
        let mut r2 = BitReader::new(&bytes2, 40).unwrap();
        assert_eq!(cli_map.read_object(&mut r2, &mut cli_cache).unwrap(), bp_guid);
        assert!(r2.at_end());
    }
}
