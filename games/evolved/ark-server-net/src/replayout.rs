//! UE 4.5 / ARK `FRepLayout` property delta replication, `FClassNetCache` RPC marshaling/dispatch,
//! and reflection extraction from cooked `ark-package` class exports.
//!
//! Wire format verified against `ShooterGameServer.pdb`:
//! - `FRepLayout::SendProperties` (`0x02662bb0`):
//!   1. `bDoChecksum` (1 bit; if 1, appends debug sentinel `0xABADF00D`)
//!   2. Sequence of `(SerializeIntPacked(relative_handle), value_bits)` for each changed property
//!      (`relative_handle` is 1-based; `0` terminates the list).
//!   3. Dynamic arrays (`FRepLayout::SendProperties_DynamicArray_r`, `0x02662630`):
//!      - `u16` array length (`ArrayNum`), followed by 1-based changed element indices + element
//!        value/sub-handle deltas, terminated by `SerializeIntPacked(0)`.
//!   4. `Role` / `RemoteRole` swap (`FRepLayout::InitFromObjectClass`, `0x02665a5c..0x02665ad0`).
//! - `FRepLayout::SendPropertiesForRPC` (`0x02666540`):
//!   - For each parameter in order: if not a `BoolProperty` (or always-present), writes 1 bit
//!     `bNonDefault`; if 1, writes the parameter value.
//! - `UNetDriver::InternalProcessRemoteFunction` (`0x025f9cd2..0x025f9d73`):
//!   - RPC block = `WriteIntWrapped(field_net_index, max_index)` + `SerializeIntPacked(params_bits)`
//!     + `params_bits`.

use crate::bitstream::{
    BitReader, BitWriter, NetName, RepMovement, Rotator, UniqueNetIdRepl, Vec3, VectorQuantize,
};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_package::fields::{self, Field, Layout, PropertyExtra};
use ark_package::{Package, PackageIndex};
use std::collections::HashMap;
use std::sync::Arc;

/// UE 4.5 `EPropertyFlags` bits used by replication & RPC reflection.
pub mod cpf {
    /// Property is replicated over the network (`CPF_Net`).
    pub const NET: u64 = 0x0000_0000_0000_0020;
    /// Function parameter (`CPF_Parm`).
    pub const PARM: u64 = 0x0000_0000_0000_0080;
    /// Output parameter (`CPF_OutParm`).
    pub const OUT_PARM: u64 = 0x0000_0000_0000_0100;
    /// Return value parameter (`CPF_ReturnParm`).
    pub const RETURN_PARM: u64 = 0x0000_0000_0000_0400;
    /// Reference parameter (`CPF_ReferenceParm`).
    pub const REFERENCE_PARM: u64 = 0x0000_0000_0800_0000;
    /// Calls `RepNotifyFunc` on client when updated (`CPF_RepNotify`).
    pub const REP_NOTIFY: u64 = 0x0000_0001_0000_0000;
    /// Skipped by default `FRepLayout` replication (`CPF_RepSkip`).
    pub const REP_SKIP: u64 = 0x0000_0080_0000_0000;
}

/// UE 4.5 `EFunctionFlags` bits used by RPC reflection (verified at `0x025f9375` and `ark-package`).
pub mod func_flags {
    pub const NET: u32 = ark_package::fields::FUNC_NET; // 0x0000_0040
    pub const NET_RELIABLE: u32 = 0x0000_0080;
    pub const NET_RESPONSE: u32 = 0x0000_0100;
    pub const NET_MULTICAST: u32 = 0x0000_4000;
    pub const NET_SERVER: u32 = 0x0020_0000;
    pub const NET_CLIENT: u32 = 0x0100_0000;
    pub const NET_VALIDATE: u32 = 0x8000_0000;
}

/// Debug sentinel written when `bDoChecksum = true` (`0x02662c88`).
const REP_CHECKSUM_SENTINEL: u32 = 0xABAD_F00D;

/// UE 4.5 `ELifetimeCondition` controlling which connections receive a replicated property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LifetimeCondition {
    #[default]
    None,
    InitialOnly,
    OwnerOnly,
    SkipOwner,
    SimulatedOnly,
    AutonomousOnly,
    SimulatedOrPhysics,
    InitialOrOwner,
    Custom,
    ReplayOrOwner,
    ReplayOnly,
    SimulatedOnlyNoReplay,
    SimulatedOrPhysicsNoReplay,
}

impl LifetimeCondition {
    /// Converts a UE 4.5 `ELifetimeCondition` integer from `FRepParentCmd::Condition`.
    pub const fn from_ue4(v: i32) -> Self {
        match v {
            1 => Self::InitialOnly,
            2 => Self::OwnerOnly,
            3 => Self::SkipOwner,
            4 => Self::SimulatedOnly,
            5 => Self::AutonomousOnly,
            6 => Self::SimulatedOrPhysics,
            7 => Self::InitialOrOwner,
            8 => Self::Custom,
            9 => Self::ReplayOrOwner,
            10 => Self::ReplayOnly,
            11 => Self::SimulatedOnlyNoReplay,
            12 => Self::SimulatedOrPhysicsNoReplay,
            _ => Self::None,
        }
    }

    /// Encodes back to the UE 4.5 `ELifetimeCondition` integer.
    pub const fn to_ue4(self) -> i32 {
        match self {
            Self::None => 0,
            Self::InitialOnly => 1,
            Self::OwnerOnly => 2,
            Self::SkipOwner => 3,
            Self::SimulatedOnly => 4,
            Self::AutonomousOnly => 5,
            Self::SimulatedOrPhysics => 6,
            Self::InitialOrOwner => 7,
            Self::Custom => 8,
            Self::ReplayOrOwner => 9,
            Self::ReplayOnly => 10,
            Self::SimulatedOnlyNoReplay => 11,
            Self::SimulatedOrPhysicsNoReplay => 12,
        }
    }

    /// Evaluates whether a property with this condition is active for `flags`.
    pub fn matches(self, flags: ReplicationFlags) -> bool {
        match self {
            Self::None | Self::Custom => true,
            Self::InitialOnly => flags.net_initial,
            Self::OwnerOnly => flags.net_owner,
            Self::SkipOwner => !flags.net_owner,
            Self::SimulatedOnly => flags.net_simulated,
            Self::AutonomousOnly => !flags.net_simulated,
            Self::SimulatedOrPhysics => flags.net_simulated || flags.rep_physics,
            Self::InitialOrOwner => flags.net_initial || flags.net_owner,
            Self::ReplayOrOwner => flags.replay || flags.net_owner,
            Self::ReplayOnly => flags.replay,
            Self::SimulatedOnlyNoReplay => flags.net_simulated && !flags.replay,
            Self::SimulatedOrPhysicsNoReplay => (flags.net_simulated || flags.rep_physics) && !flags.replay,
        }
    }
}

/// Per-connection replication context (`FReplicationFlags`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicationFlags {
    pub net_initial: bool,
    pub net_owner: bool,
    pub net_simulated: bool,
    pub rep_physics: bool,
    pub replay: bool,
    /// Native NetDormancy > DORM_Awake affects property comparison even
    /// before a viewer has an open channel. This is not scheduler state.
    pub dormant_structure: Option<DormantStructure>,
    /// Only an explicitly untameable archetype opts out of these properties.
    pub untameable_dino: bool,
}

/// Class conditions from APrimalStructureItemContainer and Seating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DormantStructure {
    pub requires_power: bool,
    pub allow_auto_activate: bool,
    pub has_seats: bool,
}

impl DormantStructure {
    // UActorChannel + FRepLayout::CompareProperties_r. These scalar fields
    // carry the native 0x2000000000000 flag, absent from the small command
    // flags. The registered layout determines which fields the class has.
    fn forces(self, name: &str) -> bool {
        match name {
            "ReplicatedHealth" | "bIsLocked" | "bIsPinLocked" | "bHasFuel"
            | "bAdminOnlyAccess" | "DoorOpenState" | "LinkedPlayerID"
            | "LinkedPlayerName" | "BedName" | "NextAllowedUseTime" => true,
            "bIsPowered" | "LinkedPowerJunctionStructureID" => self.requires_power,
            "bAutoActivateWhenNoPower" => self.allow_auto_activate,
            "SeatedCharacter" => self.has_seats,
            _ => false,
        }
    }
}

/// Replicated property wire type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropType {
    Bool,
    Byte,
    Enum { max_value: u32 },
    Int8,
    Int16,
    Int32,
    Int64,
    UInt16,
    UInt32,
    UInt64,
    Float,
    Double,
    Name,
    Str,
    Object,
    Vector,
    Vector2D,
    QuantizeVector(VectorQuantize),
    NormalVector,
    Rotator { short_precision: bool },
    /// ARK `Rotator_NetQuantizeSmartPitch` (`LastMovementDesiredRotation`): signed yaw byte,
    /// pitch-present flag bit, optional signed pitch byte; roll is not serialized (9 or 17 bits).
    /// Proven bit-exact on the real Stock C++ v361.7 trace (movement blocks desynced by exactly
    /// 2 bits under the plain `FRotator` flagged-byte reading).
    RotatorSmartPitch,
    /// `FRotator_NetQuantize::NetSerialize` (server `0x2d4e300`): pitch, yaw and roll, a signed byte each and no flags.
    RotatorBytes,
    RepMovement,
    UniqueNetId,
    NetworkGuid,
    ItemNetInfo,
    Struct { name: String, fields: Vec<(String, PropType)> },
    DynamicArray(Box<PropType>),
}

/// Wire-accurate UE 4.5 / ARK `FItemNetInfo` matching `FItemNetInfo::NetSerialize` (`0x1407a3760`).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemNetInfo {
    pub item_archetype: NetworkGuid,
    pub item_id1: u32,
    pub item_id2: u32,
    pub item_quantity: u32,
    pub custom_item_id: i32,
    pub slot_index: i32,
    pub creation_time: f64,
    pub custom_item_name: String,
    pub custom_item_description: String,
    pub is_blueprint: bool,
    pub is_engram: bool,
    pub allow_removal_from_inventory: bool,
    pub hide_from_inventory_display: bool,
    pub durability: f32,
    pub default_durability: f32,
    pub item_rating: f32,
    pub item_quality_index: u8,
    /// Must match `UPrimalItem::bUseItemStats` on the item's CDO (`0x1407a4740`): `true` for
    /// tools/weapons/armor/saddles (writes 8x `DefaultPack<u16>`), `false` for resources/consumables/structures.
    pub use_item_stats: bool,
    pub item_stat_values: [u16; 8],
    pub custom_item_data: crate::item_data::CustomItemFields,
}

impl Default for ItemNetInfo {
    fn default() -> Self {
        Self {
            item_archetype: NetworkGuid::INVALID,
            item_id1: 0,
            item_id2: 0,
            item_quantity: 1,
            custom_item_id: 0,
            slot_index: -1,
            creation_time: 0.0,
            custom_item_name: String::new(),
            custom_item_description: String::new(),
            is_blueprint: false,
            is_engram: false,
            allow_removal_from_inventory: true,
            hide_from_inventory_display: false,
            durability: 0.0,
            default_durability: 0.0,
            item_rating: 0.0,
            item_quality_index: 0,
            use_item_stats: false,
            item_stat_values: [0; 8],
            custom_item_data: Default::default(),
        }
    }
}

/// Unconditional fields preceding variable custom data. A prefix is never
/// sufficient to dispatch an RPC or to reconstruct the remainder of an item.
#[derive(Debug, PartialEq)]
pub struct ItemPrefix {
    pub item_id1: u32,
    pub item_id2: u32,
    pub item_quantity: u32,
    pub custom_item_id: i32,
    pub slot_index: i32,
    pub creation_time: f64,
}

impl ItemPrefix {
    fn read(r: &mut BitReader<'_>) -> Result<Self, String> {
        Ok(Self {
            item_id1: r.read_u32()?,
            item_id2: r.read_u32()?,
            item_quantity: read_default_pack_u32(r, 0)?,
            custom_item_id: read_default_pack_i32(r, 0)?,
            slot_index: read_default_pack_i32(r, 0)?,
            creation_time: read_pack_time(r, 0.0)?,
        })
    }
}

impl ItemNetInfo {
    /// Serializes `FItemNetInfo` bit-for-bit matching `FItemNetInfo::NetSerialize` (`0x1407a3760`).
    pub fn write_net_serialize(
        &self,
        w: &mut BitWriter,
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) {
        // 1. ItemArchetype (TSubclassOf<UPrimalItem>)
        pm.write_object_ref(w, self.item_archetype, cache);
        // 2. ItemID1, ItemID2 (raw LE u32s)
        w.write_u32(self.item_id1);
        w.write_u32(self.item_id2);
        // 3. DefaultPack<uint32>(ItemQuantity, 0)
        write_default_pack_u32(w, self.item_quantity, 0);
        // 4. DefaultPack<int32>(CustomItemID, 0)
        write_default_pack_i32(w, self.custom_item_id, 0);
        // 5. DefaultPack<int32>(SlotIndex, 0)
        write_default_pack_i32(w, self.slot_index, 0);
        // 6. PackTime(CreationTime, 0.0)
        write_pack_time(w, self.creation_time, 0.0);
        // 7. CustomItemName / CustomItemDescription
        let has_custom_text =
            !self.custom_item_name.is_empty() || !self.custom_item_description.is_empty();
        w.write_bit(has_custom_text);
        if has_custom_text {
            w.write_fstring(&self.custom_item_name);
            w.write_fstring(&self.custom_item_description);
        }
        // 8. PackTime(UploadEarliestValidTime, 0.0) -> 0.0 (1 bit = true)
        write_pack_time(w, 0.0, 0.0);
        // 9. SteamUserItemID array present = false
        w.write_bit(false);
        // 10. 11 boolean flags (0xb bits)
        let mut flags: u16 = 0;
        if self.is_blueprint {
            flags |= 1 << 0;
        }
        if self.is_engram {
            flags |= 1 << 1;
        }
        if self.allow_removal_from_inventory {
            flags |= 1 << 5;
        }
        if self.hide_from_inventory_display {
            flags |= 1 << 6;
        }
        w.write_u64_bits(u64::from(flags), 11);
        // 11. bHasCraftData = false
        w.write_bit(false);
        // 12. bHasCrafterName = false
        w.write_bit(false);
        // 13. DefaultPack<uint32>(WeaponClipAmmo, default) -> equal to default (0)
        w.write_bit(false);
        // 14. bHasDurabilityOrQuality
        // Verified directly in `FItemNetInfo::NetSerialize` (`0x1408ac318..0x1408ac46f`):
        // - `has_dur` is true iff `ItemDurability != 0 || ItemRating != 0 || ExpirationTimeUTC != 0 || ItemQualityIndex != 0`.
        // - Inside the block, `DefaultPack<float>(ItemDurability, CDO->ItemStatInfos[Durability].InitialValueConstant)`
        //   packs against `self.default_durability` (so broken primitive tools omit the block -> 0.0 red broken;
        //   broken Apprentice+ items emit bit=1 + 0.0f != CDO default -> 0.0 red broken; full tools emit bit=0 -> CDO default).
        let has_dur = self.durability != 0.0
            || self.item_rating != 0.0
            || self.item_quality_index != 0;
        w.write_bit(has_dur);
        if has_dur {
            write_default_pack_f32(w, self.durability, self.default_durability);
            write_default_pack_f32(w, self.item_rating, 0.0);
            write_default_pack_u32(w, 0, 0); // ExpirationTimeUTC
            write_default_pack_u8(w, self.item_quality_index, 0);
            w.write_bit(false); // ClassPack(ItemCustomClass == None)
        }
        // 15. CDO-gated ItemStatValues[8] (NO presence bit on wire!)
        if self.use_item_stats {
            for &sv in &self.item_stat_values {
                write_default_pack_u16(w, sv, 0);
            }
        }
        // 16. bHasColorsOrSkin = false
        w.write_bit(false);
        crate::item_data::write_data(w, pm, cache, &self.custom_item_data);
        // 18. bHasSpoilingTime = false
        w.write_bit(false);
    }

    /// Deserializes a subset of `FItemNetInfo` (for unit/roundtrip verification).
    /// The explicit `use_item_stats` always wins over any hint recorded on `pm`.
    pub fn read_net_serialize(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        use_item_stats: bool,
    ) -> Result<Self, String> {
        Self::read_net_serialize_with_default(r, pm, use_item_stats, 0.0)
    }

    /// Deserializes `FItemNetInfo` with the CDO's `default_durability` matching
    /// `FItemNetInfo::NetSerialize` (`0x1408ac424`).
    /// The explicit `use_item_stats` always wins over any hint recorded on `pm`.
    pub fn read_net_serialize_with_default(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        use_item_stats: bool,
        default_durability: f32,
    ) -> Result<Self, String> {
        Self::read_net_serialize_inner(r, pm, Some(use_item_stats), default_durability)
    }

    /// Deserializes `FItemNetInfo` deciding the eight-stat block from the hint
    /// recorded on `pm` for the archetype GUID just read
    /// ([`PackageMapClient::set_item_stats_hint`]); no hint means no stat block.
    /// This is the passive path used by generic property/RPC decoding.
    pub fn read_net_serialize_with_hint(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
    ) -> Result<Self, String> {
        Self::read_net_serialize_inner(r, pm, None, 0.0)
    }

    // A recorded server may have different mod defaults from the local cook.
    // For a framed RPC with only trailing booleans, the exact end of the item
    // is known independently. When both decodings fill it exactly, the item's
    // own cooked class says which one it is; without that it stays unread.
    fn read_framed(r: &mut BitReader<'_>, pm: &mut PackageMapClient, tail: usize) -> Result<Self, String> {
        let mut found = None;
        let mut failures = Vec::new();
        for stats in [false,true] {
            let mut trial = r.clone();
            let mut scratch = PackageMapClient::new();
            match Self::read_net_serialize(&mut trial, &mut scratch, stats) {
                Ok(item) if trial.bits_left() == tail => {
                    if found.replace(stats).is_some() {
                        found = Some(pm.item_stats_hint(item.item_archetype).ok_or("ambiguous framed ItemNetInfo layout")?);
                    }
                }
                Ok(_) => failures.push(format!("stats={stats}: {} bits left, expected {tail}",trial.bits_left())),
                Err(error) => failures.push(format!("stats={stats}: {error}")),
            }
        }
        let stats = found.ok_or_else(|| format!("ItemNetInfo frame mismatch ({})", failures.join("; ")))?;
        Self::read_net_serialize(r, pm, stats)
    }

    fn read_net_serialize_inner(
        r: &mut BitReader<'_>,
        pm: &mut PackageMapClient,
        use_item_stats: Option<bool>,
        default_durability: f32,
    ) -> Result<Self, String> {
        let item_archetype = pm.read_object_ref(r)?;
        // The stat block has no presence bit: stock gates it on the archetype
        // CDO's `bUseItemStats`. Explicit callers pass `Some(..)`; the passive
        // generic reader passes `None` and falls back to the per-package-map
        // hint keyed by the archetype GUID read above (unset = `false`).
        let use_item_stats =
            use_item_stats.unwrap_or_else(|| pm.item_stats_hint(item_archetype).unwrap_or(false));
        let ItemPrefix { item_id1, item_id2, item_quantity, custom_item_id, slot_index, creation_time } =
            ItemPrefix::read(r)?;
        let (custom_item_name, custom_item_description) = if r.read_bit()? {
            (r.read_fstring()?, r.read_fstring()?)
        } else {
            (String::new(), String::new())
        };
        let _upload_time = read_pack_time(r, 0.0)?;
        if r.read_bit()? {
            return Err("SteamUserItemID array decoding not implemented".into());
        }
        let flags = r.read_u64_bits(11)? as u16;
        if r.read_bit()? {
            let _cq = read_default_pack_u32(r, 1)?;
            let _ct = read_pack_time(r, 0.0)?;
            let _cs = read_default_pack_f32(r, 0.0)?;
            let _cb = read_default_pack_f32(r, 0.0)?;
        }
        if r.read_bit()? {
            let _ = r.read_fstring()?;
            let _ = r.read_fstring()?;
        }
        let _clip = read_default_pack_u32(r, 0)?;
        let (mut durability, mut item_rating, mut item_quality_index) = (0.0, 0.0, 0);
        if r.read_bit()? {
            durability = read_default_pack_f32(r, default_durability)?;
            item_rating = read_default_pack_f32(r, 0.0)?;
            let _exp = read_default_pack_u32(r, 0)?;
            item_quality_index = read_default_pack_u8(r, 0)?;
            if r.read_bit()? {
                let _ = pm.read_object_ref(r)?;
            }
        }
        let mut item_stat_values = [0u16; 8];
        if use_item_stats {
            for sv in &mut item_stat_values {
                *sv = read_default_pack_u16(r, 0)?;
            }
        }
        if r.read_bit()? {
            for _ in 0..6 {
                let _ = read_default_pack_u16(r, 0)?;
            }
            if r.read_bit()? {
                let _ = pm.read_object_ref(r)?;
            }
        }
        let custom_item_data = crate::item_data::read_data(r, pm)?;
        if r.read_bit()? {
            let _ = read_pack_time(r, creation_time)?;
            let _ = read_pack_time(r, creation_time)?;
        }
        Ok(Self {
            item_archetype,
            item_id1,
            item_id2,
            item_quantity,
            custom_item_id,
            slot_index,
            creation_time,
            custom_item_name,
            custom_item_description,
            is_blueprint: (flags & (1 << 0)) != 0,
            is_engram: (flags & (1 << 1)) != 0,
            allow_removal_from_inventory: (flags & (1 << 5)) != 0,
            hide_from_inventory_display: (flags & (1 << 6)) != 0,
            durability,
            default_durability,
            item_rating,
            item_quality_index,
            use_item_stats,
            item_stat_values,
            custom_item_data,
        })
    }
}

fn write_default_pack_u32(w: &mut BitWriter, val: u32, default: u32) {
    let non_default = val != default;
    w.write_bit(non_default);
    if non_default {
        w.write_int_packed(val);
    }
}

fn read_default_pack_u32(r: &mut BitReader<'_>, default: u32) -> Result<u32, String> {
    if r.read_bit()? {
        r.read_int_packed()
    } else {
        Ok(default)
    }
}

fn write_default_pack_i32(w: &mut BitWriter, val: i32, default: i32) {
    let non_default = val != default;
    w.write_bit(non_default);
    if non_default {
        w.write_i32(val);
    }
}

fn read_default_pack_i32(r: &mut BitReader<'_>, default: i32) -> Result<i32, String> {
    if r.read_bit()? {
        r.read_i32()
    } else {
        Ok(default)
    }
}

pub(crate) fn write_default_pack_f32(w: &mut BitWriter, val: f32, default: f32) {
    let non_default = val != default;
    w.write_bit(non_default);
    if non_default {
        w.write_f32(val);
    }
}

pub(crate) fn read_default_pack_f32(r: &mut BitReader<'_>, default: f32) -> Result<f32, String> {
    if r.read_bit()? {
        r.read_f32()
    } else {
        Ok(default)
    }
}

fn write_default_pack_u16(w: &mut BitWriter, val: u16, default: u16) {
    let non_default = val != default;
    w.write_bit(non_default);
    if non_default {
        w.write_u16(val);
    }
}

fn read_default_pack_u16(r: &mut BitReader<'_>, default: u16) -> Result<u16, String> {
    if r.read_bit()? {
        r.read_u16()
    } else {
        Ok(default)
    }
}

fn write_default_pack_u8(w: &mut BitWriter, val: u8, default: u8) {
    let non_default = val != default;
    w.write_bit(non_default);
    if non_default {
        w.write_u8(val);
    }
}

fn read_default_pack_u8(r: &mut BitReader<'_>, default: u8) -> Result<u8, String> {
    if r.read_bit()? {
        r.read_u8()
    } else {
        Ok(default)
    }
}

/// Exact `PackTime` (`0x1407a25f0`).
fn write_pack_time(w: &mut BitWriter, val: f64, base: f64) {
    let is_zero = val == 0.0;
    w.write_bit(is_zero);
    if is_zero {
        return;
    }
    let rel = (val - base).abs() < val;
    w.write_bit(rel);
    let mut t = if rel { val - base } else { val };
    let neg = t < 0.0;
    w.write_bit(neg);
    if neg {
        t = -t;
    }
    let whole = t.trunc() as u32;
    let frac = ((t - t.trunc()) * 32.0) as u32;
    w.write_int_packed(whole);
    w.write_u64_bits(u64::from(frac & 0x1F), 5);
}

fn read_pack_time(r: &mut BitReader<'_>, base: f64) -> Result<f64, String> {
    if r.read_bit()? {
        return Ok(0.0);
    }
    let rel = r.read_bit()?;
    let neg = r.read_bit()?;
    let whole = r.read_int_packed()?;
    let frac = r.read_u64_bits(5)? as u32;
    let mut t = f64::from(whole) + f64::from(frac) / 32.0;
    if neg {
        t = -t;
    }
    Ok(if rel { base + t } else { t })
}

/// UE 4.5 `UByteProperty::NetSerializeItem` (`0x1fb8c40`): `FMath::CeilLogTwo(Enum->Names.Num() - 1)`.
pub const fn enum_bits(names: u32) -> usize {
    let x = names.saturating_sub(1);
    if x <= 1 {
        return 0;
    }
    (32 - (x - 1).leading_zeros()) as usize
}

impl PropType {
    /// Default / zero-initialized value for a property of this type (used by RPC default-elision
    /// and initial shadow state).
    pub fn default_value(&self) -> PropValue {
        match self {
            Self::Bool => PropValue::Bool(false),
            Self::Byte => PropValue::Byte(0),
            Self::Enum { .. } => PropValue::Byte(0),
            Self::Int8 => PropValue::Int8(0),
            Self::Int16 => PropValue::Int16(0),
            Self::Int32 => PropValue::Int32(0),
            Self::Int64 => PropValue::Int64(0),
            Self::UInt16 => PropValue::UInt16(0),
            Self::UInt32 => PropValue::UInt32(0),
            Self::UInt64 => PropValue::UInt64(0),
            Self::Float => PropValue::Float(0.0),
            Self::Double => PropValue::Double(0.0),
            Self::Name => PropValue::Name(NetName::Hardcoded(0)),
            Self::Str => PropValue::Str(String::new()),
            Self::Object => PropValue::Object(NetworkGuid::INVALID),
            Self::Vector | Self::QuantizeVector(_) | Self::NormalVector => PropValue::Vector(Vec3::ZERO),
            Self::Vector2D => PropValue::Vector2D(0.0, 0.0),
            Self::Rotator { .. } | Self::RotatorSmartPitch | Self::RotatorBytes => PropValue::Rotator(Rotator::ZERO),
            Self::RepMovement => PropValue::RepMovement(RepMovement::default()),
            Self::UniqueNetId => PropValue::UniqueNetId(UniqueNetIdRepl(None)),
            Self::NetworkGuid => PropValue::NetworkGuid(NetworkGuid::INVALID),
            Self::ItemNetInfo => PropValue::ItemNetInfo(Box::default()),
            Self::Struct { fields, .. } => {
                PropValue::Struct(fields.iter().map(|(_, ty)| ty.default_value()).collect())
            }
            Self::DynamicArray(_) => PropValue::Array(Vec::new()),
        }
    }

    pub fn is_bool(&self) -> bool {
        matches!(self, Self::Bool)
    }

    /// Name of the first empty-field `Struct` reachable through struct fields
    /// (Stage 142). `DynamicArray` stops the walk: an empty array of any
    /// element type is valid wire data (count 0), while a present element is
    /// caught by the `write_prop_value`/`read_prop_value` guards.
    pub fn empty_struct_name(&self) -> Option<&str> {
        match self {
            Self::Struct { name, fields } => {
                if fields.is_empty() {
                    Some(name.as_str())
                } else {
                    fields.iter().find_map(|(_, ty)| ty.empty_struct_name())
                }
            }
            _ => None,
        }
    }
}

/// Concrete replicated property value.
#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    Bool(bool),
    Byte(u8),
    Int8(i8),
    Int16(i16),
    Int32(i32),
    Int64(i64),
    UInt16(u16),
    UInt32(u32),
    UInt64(u64),
    Float(f32),
    Double(f64),
    Name(NetName),
    Str(String),
    Object(NetworkGuid),
    Vector(Vec3),
    Vector2D(f32, f32),
    Rotator(Rotator),
    RepMovement(RepMovement),
    UniqueNetId(UniqueNetIdRepl),
    NetworkGuid(NetworkGuid),
    ItemNetInfo(Box<ItemNetInfo>),
    Struct(Vec<PropValue>),
    Array(Vec<PropValue>),
}

impl PropValue {
    /// Bit-exact equality (handles `f32`/`f64` via `to_bits` so `-0.0` / `NaN` don't cause infinite resends).
    pub fn net_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Byte(a), Self::Byte(b)) => a == b,
            (Self::Int8(a), Self::Int8(b)) => a == b,
            (Self::Int16(a), Self::Int16(b)) => a == b,
            (Self::Int32(a), Self::Int32(b)) => a == b,
            (Self::Int64(a), Self::Int64(b)) => a == b,
            (Self::UInt16(a), Self::UInt16(b)) => a == b,
            (Self::UInt32(a), Self::UInt32(b)) => a == b,
            (Self::UInt64(a), Self::UInt64(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Double(a), Self::Double(b)) => a.to_bits() == b.to_bits(),
            (Self::Name(a), Self::Name(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Vector(a), Self::Vector(b)) => {
                a.x.to_bits() == b.x.to_bits()
                    && a.y.to_bits() == b.y.to_bits()
                    && a.z.to_bits() == b.z.to_bits()
            }
            (Self::Vector2D(ax, ay), Self::Vector2D(bx, by)) => {
                ax.to_bits() == bx.to_bits() && ay.to_bits() == by.to_bits()
            }
            (Self::Rotator(a), Self::Rotator(b)) => {
                a.pitch.to_bits() == b.pitch.to_bits()
                    && a.yaw.to_bits() == b.yaw.to_bits()
                    && a.roll.to_bits() == b.roll.to_bits()
            }
            (Self::UniqueNetId(a), Self::UniqueNetId(b)) => a == b,
            (Self::NetworkGuid(a), Self::NetworkGuid(b)) => a == b,
            (Self::ItemNetInfo(a), Self::ItemNetInfo(b)) => a == b,
            (Self::RepMovement(a), Self::RepMovement(b)) => {
                // FRepMovement::operator== (0x142681d80). The serialization
                // choice for yaw alone is not a change. Pitch becomes
                // significant when enabled, and roll is never compared.
                a.simulated_physic_sleep == b.simulated_physic_sleep
                    && a.rep_physics == b.rep_physics
                    && a.compressed_rotation_pitch == b.compressed_rotation_pitch
                    && a.linear_velocity_hq == b.linear_velocity_hq
                    && a.location.dist_sq(b.location) < 1.0
                    && a.linear_velocity.dist_sq(b.linear_velocity) < 1.0
                    && a.angular_velocity.dist_sq(b.angular_velocity) < 1.0
                    && (a.rotation.yaw - b.rotation.yaw).abs() <= 1.25
                    && (!a.compressed_rotation_pitch || (a.rotation.pitch - b.rotation.pitch).abs() <= 1.25)
            }
            (Self::Struct(a), Self::Struct(b)) | (Self::Array(a), Self::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.net_eq(y))
            }
            _ => false,
        }
    }
}

/// Serializes one `PropValue` according to `ty` onto `w` (matching UE 4.5 `UProperty::NetSerializeItem`).
pub fn write_prop_value(
    w: &mut BitWriter,
    ty: &PropType,
    val: &PropValue,
    pm: &mut PackageMapClient,
    cache: &NetGuidCache,
) -> Result<(), String> {
    match (ty, val) {
        (PropType::Bool, PropValue::Bool(b)) => w.write_bit(*b),
        (PropType::Byte, PropValue::Byte(b)) => w.write_u8(*b),
        (PropType::Enum { max_value }, PropValue::Byte(b)) => {
            if *max_value > 1 && *max_value <= 256 {
                let bits = enum_bits(*max_value);
                if bits > 0 {
                    w.write_u64_bits(u64::from(*b), bits);
                }
            } else {
                w.write_u8(*b);
            }
        }
        (PropType::Int8, PropValue::Int8(v)) => w.write_i8(*v),
        (PropType::Int16, PropValue::Int16(v)) => w.write_i16(*v),
        (PropType::Int32, PropValue::Int32(v)) => w.write_i32(*v),
        (PropType::Int64, PropValue::Int64(v)) => w.write_i64(*v),
        (PropType::UInt16, PropValue::UInt16(v)) => w.write_u16(*v),
        (PropType::UInt32, PropValue::UInt32(v)) => w.write_u32(*v),
        (PropType::UInt64, PropValue::UInt64(v)) => w.write_u64(*v),
        (PropType::Float, PropValue::Float(v)) => w.write_f32(*v),
        (PropType::Double, PropValue::Double(v)) => w.write_f64(*v),
        (PropType::Name, PropValue::Name(n)) => w.write_net_name(n),
        (PropType::Str, PropValue::Str(s)) => w.write_fstring(s),
        (PropType::Object, PropValue::Object(g)) => pm.write_object_ref(w, *g, cache),
        (PropType::Vector, PropValue::Vector(v)) => w.write_vec3(*v),
        (PropType::Vector2D, PropValue::Vector2D(x, y)) => {
            w.write_f32(*x);
            w.write_f32(*y);
        }
        (PropType::QuantizeVector(q), PropValue::Vector(v)) => w.write_packed_vec3(*v, *q),
        (PropType::NormalVector, PropValue::Vector(v)) => w.write_normal_vec3(*v),
        (PropType::Rotator { short_precision }, PropValue::Rotator(r)) => {
            w.write_rotator_net(*r, *short_precision)
        }
        (PropType::RotatorSmartPitch, PropValue::Rotator(r)) => {
            w.write_i8(crate::bitstream::compress_signed_angle_byte(r.yaw));
            let pitch_b = crate::bitstream::compress_signed_angle_byte(r.pitch);
            w.write_bit(pitch_b != 0);
            if pitch_b != 0 {
                w.write_i8(pitch_b);
            }
        }
        (PropType::RotatorBytes, PropValue::Rotator(r)) => {
            for angle in [r.pitch, r.yaw, r.roll] { w.write_i8(crate::bitstream::compress_signed_angle_byte(angle)); }
        }
        (PropType::RepMovement, PropValue::RepMovement(m)) => w.write_rep_movement(m),
        (PropType::UniqueNetId, PropValue::UniqueNetId(id)) => w.write_unique_net_id(id),
        (PropType::NetworkGuid, PropValue::NetworkGuid(g)) => w.write_u32(g.0),
        (PropType::ItemNetInfo, PropValue::ItemNetInfo(info)) => {
            info.write_net_serialize(w, pm, cache);
        }
        (PropType::Struct { name, fields }, PropValue::Struct(vals)) => {
            // Stage 142 hard guard: an empty-field struct writes ZERO bits, which
            // the peer reads as a truncated bunch (EOF -> disconnect). Never emit
            // it silently — every struct on the wire must have a real schema.
            if fields.is_empty() {
                return Err(format!(
                    "REFUSING to encode struct '{name}' with no fields (would silently write 0 bits); \
                     add its PDB-verified schema to gen_layouts::resolve_struct_type"
                ));
            }
            if fields.len() != vals.len() {
                return Err(format!("struct field count mismatch: {} vs {}", fields.len(), vals.len()));
            }
            for ((_, fty), fv) in fields.iter().zip(vals.iter()) {
                write_prop_value(w, fty, fv, pm, cache)?;
            }
        }
        (PropType::DynamicArray(inner), PropValue::Array(items)) => {
            // Full serialization (used in RPC params, `SerializeProperties_DynamicArray_r` 0x26662d0):
            // `u16` count + elements.
            let n = u16::try_from(items.len()).map_err(|_| "RPC array exceeds u16::MAX")?;
            w.write_u16(n);
            for item in items {
                write_prop_value(w, inner, item, pm, cache)?;
            }
        }
        _ => return Err(format!("type/value mismatch: {ty:?} vs {val:?}")),
    }
    Ok(())
}

/// Deserializes one `PropValue` according to `ty` from `r`.
pub fn read_prop_value(
    r: &mut BitReader<'_>,
    ty: &PropType,
    pm: &mut PackageMapClient,
    _cache: &mut NetGuidCache,
) -> Result<PropValue, String> {
    Ok(match ty {
        PropType::Bool => PropValue::Bool(r.read_bit()?),
        PropType::Byte => PropValue::Byte(r.read_u8()?),
        PropType::Enum { max_value } => {
            if *max_value > 1 && *max_value <= 256 {
                let bits = enum_bits(*max_value);
                if bits > 0 {
                    PropValue::Byte(r.read_u64_bits(bits)? as u8)
                } else {
                    PropValue::Byte(0)
                }
            } else {
                PropValue::Byte(r.read_u8()?)
            }
        }
        PropType::Int8 => PropValue::Int8(r.read_i8()?),
        PropType::Int16 => PropValue::Int16(r.read_i16()?),
        PropType::Int32 => PropValue::Int32(r.read_i32()?),
        PropType::Int64 => PropValue::Int64(r.read_i64()?),
        PropType::UInt16 => PropValue::UInt16(r.read_u16()?),
        PropType::UInt32 => PropValue::UInt32(r.read_u32()?),
        PropType::UInt64 => PropValue::UInt64(r.read_u64()?),
        PropType::Float => PropValue::Float(r.read_f32()?),
        PropType::Double => PropValue::Double(r.read_f64()?),
        PropType::Name => PropValue::Name(r.read_net_name()?),
        PropType::Str => PropValue::Str(r.read_fstring()?),
        PropType::Object => PropValue::Object(pm.read_object_ref(r)?),
        PropType::Vector => PropValue::Vector(r.read_vec3()?),
        PropType::Vector2D => PropValue::Vector2D(r.read_f32()?, r.read_f32()?),
        PropType::QuantizeVector(q) => PropValue::Vector(r.read_packed_vec3(*q)?),
        PropType::NormalVector => PropValue::Vector(r.read_normal_vec3()?),
        PropType::Rotator { short_precision } => {
            PropValue::Rotator(r.read_rotator_net(*short_precision)?)
        }
        PropType::RotatorSmartPitch => {
            let yaw = crate::bitstream::decompress_signed_angle_byte(r.read_i8()?);
            let pitch = if r.read_bit()? {
                crate::bitstream::decompress_signed_angle_byte(r.read_i8()?)
            } else {
                0.0
            };
            PropValue::Rotator(Rotator::new(pitch, yaw, 0.0))
        }
        PropType::RotatorBytes => {
            let mut angle = || Ok::<f32, String>(crate::bitstream::decompress_signed_angle_byte(r.read_i8()?));
            PropValue::Rotator(Rotator::new(angle()?, angle()?, angle()?))
        }
        PropType::RepMovement => PropValue::RepMovement(r.read_rep_movement()?),
        PropType::UniqueNetId => PropValue::UniqueNetId(r.read_unique_net_id()?),
        PropType::NetworkGuid => PropValue::NetworkGuid(NetworkGuid(r.read_u32()?)),
        PropType::ItemNetInfo => {
            // Passive decode: the eight-stat block is gated by the archetype
            // CDO's `bUseItemStats`, which the wire does not carry. Consult the
            // hint recorded on this package map for the archetype GUID read
            // inside `read_net_serialize_with_hint` (unset = no stat block, the
            // previous behavior). Hardcoding `false` here desynced every
            // stat-bearing item (e.g. MetalPick read 200 bits instead of 238,
            // inventing handle 56 from the stat bytes instead of handle 19).
            PropValue::ItemNetInfo(Box::new(ItemNetInfo::read_net_serialize_with_hint(r, pm)?))
        }
        PropType::Struct { name, fields } => {
            if fields.is_empty() {
                return Err(format!(
                    "REFUSING to decode struct '{name}' with no fields (schema missing; \
                     would silently consume 0 bits and desync the bunch)"
                ));
            }
            let mut vals = Vec::with_capacity(fields.len());
            for (_, fty) in fields {
                vals.push(read_prop_value(r, fty, pm, _cache)?);
            }
            PropValue::Struct(vals)
        }
        PropType::DynamicArray(inner) => {
            let count = usize::from(r.read_u16()?);
            if count > 4096 {
                return Err(format!("RPC array length {count} exceeds cap"));
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(read_prop_value(r, inner, pm, _cache)?);
            }
            PropValue::Array(items)
        }
    })
}

/// One replicated property entry in [`RepLayout`] (`FRepParentCmd` + `FRepLayoutCmd`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepProperty {
    /// 1-based `RelativeHandle` used on the wire.
    pub handle: u16,
    pub name: String,
    pub array_index: u32,
    pub ty: PropType,
    pub condition: LifetimeCondition,
    pub rep_notify: Option<String>,
}

/// Compiled UE 4.5 `FRepLayout` for one `UClass` or `UScriptStruct`.
#[derive(Clone, Debug)]
pub struct RepLayout {
    pub class_name: String,
    pub properties: Vec<RepProperty>,
    by_name: HashMap<String, usize>,
    by_handle: HashMap<u16, usize>,
    /// Indices of `Role` and `RemoteRole` (swapped during remote replication per `0x02665a5c`).
    pub role_index: Option<usize>,
    pub remote_role_index: Option<usize>,
    /// Optional debug checksum sentinel (`net.RepLayout.DoChecksum`).
    pub do_checksum: bool,
}

impl RepLayout {
    pub fn builder(class_name: impl Into<String>) -> RepLayoutBuilder {
        RepLayoutBuilder {
            class_name: class_name.into(),
            properties: Vec::new(),
            do_checksum: false,
        }
    }

    /// Builds a [`RepLayout`] and [`ClassNetCache`] directly from a cooked `ark_package::Package`
    /// class export (`UClass` / `BlueprintGeneratedClass`).
    ///
    /// Walks the class's `Children` linked list (`Field::Property` with `CPF_Net` and not
    /// `CPF_RepSkip`, and `Field::Function` with `FUNC_Net`), resolving property types, static
    /// `ArrayDim`, `RepNotifyFunc`, and RPC parameter lists directly from the package metadata.
    pub fn from_package_class(
        pkg: &Package,
        raw_file: &[u8],
        class_export_1based: PackageIndex,
    ) -> Result<(Self, ClassNetCache), String> {
        let cls_idx = usize::try_from(class_export_1based - 1)
            .map_err(|_| format!("invalid class export index {class_export_1based}"))?;
        let cls_exp = pkg
            .exports
            .get(cls_idx)
            .ok_or_else(|| format!("class export {class_export_1based} out of range"))?;
        let class_name = pkg.name(cls_exp.object_name);

        let cls_field = read_export_field(pkg, raw_file, class_export_1based)?;
        let Field::Class(cls) = cls_field else {
            return Err(format!("export {class_export_1based} ({class_name}) is not a Class"));
        };

        let mut layout_builder = RepLayout::builder(&class_name);
        let mut rpc_defs = Vec::new();

        // Walk `UStruct::Children` linked list via `Next`.
        let mut cur = cls.st.children;
        let mut guard = 0usize;
        while cur > 0 && guard < 4096 {
            guard += 1;
            let exp_idx = (cur - 1) as usize;
            let exp = pkg
                .exports
                .get(exp_idx)
                .ok_or_else(|| format!("child export {cur} out of range"))?;
            let field_name = pkg.name(exp.object_name);
            let field_class_name = pkg.class_of(exp);
            let field = read_export_field(pkg, raw_file, cur)?;
            match field {
                Field::Property { next, array_dim, flags, rep_notify, extra } => {
                    if (flags & cpf::NET) != 0 && (flags & cpf::REP_SKIP) == 0 {
                        let ty = prop_type_from_package(pkg, raw_file, &field_class_name, extra)?;
                        let notify = if (flags & cpf::REP_NOTIFY) != 0 && !pkg.is_none(rep_notify) {
                            Some(pkg.name(rep_notify))
                        } else {
                            None
                        };
                        let dim = array_dim.max(1) as u32;
                        for ai in 0..dim {
                            let pname = if dim > 1 { format!("{field_name}[{ai}]") } else { field_name.clone() };
                            layout_builder.add_with_index(pname, ai, ty.clone(), LifetimeCondition::None, notify.clone());
                        }
                    }
                    cur = next;
                }
                Field::Function { st, flags, rep_offset: _ } => {
                    if (flags & func_flags::NET) != 0 {
                        let params = extract_function_params(pkg, raw_file, st.children)?;
                        rpc_defs.push(RpcFunctionDef {
                            name: field_name,
                            flags,
                            params,
                        });
                    }
                    cur = st.next;
                }
                Field::ScriptStruct { st, .. } => cur = st.next,
                Field::Class(c) => cur = c.st.next,
                Field::Enum { next, .. } => cur = next,
            }
        }

        let layout = layout_builder.build();
        let cache = ClassNetCache::new(&class_name, 0, rpc_defs);
        Ok((layout, cache))
    }

    pub fn property_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    pub fn property_by_handle(&self, handle: u16) -> Option<(usize, &RepProperty)> {
        if handle == 0 {
            return None;
        }
        let &idx = self.by_handle.get(&handle)?;
        self.properties.get(idx).map(|p| (idx, p))
    }

    /// Sets one property value in `values` by name, returning `true` if found.
    pub fn set_by_name(&self, values: &mut [PropValue], name: &str, val: PropValue) -> bool {
        self.set_by_name_changed(values, name, val).0
    }

    /// Sets one property value in `values` by name, returning `(found, changed)`.
    /// `changed` is `false` when the stored value already equals `val`.
    pub fn set_by_name_changed(
        &self,
        values: &mut [PropValue],
        name: &str,
        val: PropValue,
    ) -> (bool, bool) {
        if let Some(idx) = self.property_index(name)
            && idx < values.len()
        {
            if values[idx] == val {
                return (true, false);
            }
            values[idx] = val;
            return (true, true);
        }
        (false, false)
    }

    /// Reads one property value from `values` by name.
    pub fn get_by_name<'a>(&self, values: &'a [PropValue], name: &str) -> Option<&'a PropValue> {
        let idx = self.property_index(name)?;
        values.get(idx)
    }

    /// The decoder reports server field names. ReceiveProperties writes
    /// Role and RemoteRole into the opposite slots in the client's state.
    pub(crate) fn received_wire_value<'a>(&self, values: &'a [PropValue], name: &str) -> Option<&'a PropValue> {
        values.get(self.swapped_index(self.property_index(name)?))
    }

    pub fn default_values(&self) -> Vec<PropValue> {
        self.properties.iter().map(|p| p.ty.default_value()).collect()
    }

    /// Compares `current` property values against `shadow`, writes changed handles in ascending
    /// UE 4.5 `FRepLayout::SendProperties` wire order, updates `shadow` for sent properties, and
    /// returns the number of changed properties written.
    pub fn send_properties(
        &self,
        w: &mut BitWriter,
        current: &[PropValue],
        shadow: &mut RepState,
        flags: ReplicationFlags,
        pm: &mut PackageMapClient,
        cache: &NetGuidCache,
    ) -> Result<usize, String> {
        if current.len() != self.properties.len() {
            return Err(format!(
                "RepLayout {}: expected {} values, got {}",
                self.class_name,
                self.properties.len(),
                current.len()
            ));
        }
        shadow.ensure_initialized(self);

        // Compute changed indices first so we know whether anything actually changed.
        let mut changed: Vec<(u16, usize)> = Vec::new();
        for (idx, prop) in self.properties.iter().enumerate() {
            // Handle 0 marks a local-only shadow slot (not transmitted on the wire).
            if prop.handle == 0 {
                continue;
            }
            if !prop.condition.matches(flags) {
                continue;
            }
            // APrimalDinoCharacter::GetLifetimeReplicatedProps registers
            // this block only under bCanBeTamed. Their handles stay fixed
            // even when saved values are nonzero on an untameable class.
            if flags.untameable_dino && matches!(prop.name.as_str(),
                "bTamingHasFood" | "TamedFollowTarget" | "AttackMyTargetForPlayerController" |
                "TamingTeamID" | "CurrentTameAffinity" | "RequiredTameAffinity" |
                "TameIneffectivenessModifier" | "bHasPlayerController")
            {
                continue;
            }
            // UE 4.5 `FRepLayout::SendProperties_r` (`0x142662900`) sends `RemoteRole` (handle 4)
            // and `Role` (handle 13) unswapped on the wire; the receiver (`FRepLayout::ReadProperty`,
            // `0x142662d70`) swaps them via `FRepParentCmd::RoleSwapIndex` into the client actor.
            // Per `UNetDriver::ServerReplicateActors_ProcessPrioritizedActors`, non-owning clients
            // (`flags.net_simulated`) must receive `ROLE_SimulatedProxy (1)` for an actor whose
            // server `RemoteRole` is `ROLE_AutonomousProxy (2)` (e.g. another player's pawn or
            // ridden dino).
            let downgrade_remote_role = self.remote_role_index == Some(idx)
                && flags.net_simulated
                && matches!(current[idx], PropValue::Byte(2));
            let simulated_role = PropValue::Byte(1);
            let live_val = if downgrade_remote_role {
                &simulated_role
            } else {
                &current[idx]
            };
            // FObjectReplicator::InitWithObject seeds recent properties from
            // the class default object. Zero and false can be real overrides.
            if !live_val.net_eq(&shadow.values[idx])
                || flags.dormant_structure.is_some_and(|structure| structure.forces(&prop.name))
            {
                changed.push((prop.handle, idx));
            }
        }

        if changed.is_empty() {
            return Ok(0);
        }

        // UE 4.5 `FRepLayout::ReceiveProperties_r` (`0x2663910`) walks Cmds strictly sequentially,
        // so wire handles MUST be emitted in strictly ascending `RelativeHandle` order.
        changed.sort_unstable_by_key(|&(h, _)| h);

        // `FRepLayout::SendProperties` (`0x02662c1d`): bDoChecksum bit.
        w.write_bit(self.do_checksum);

        for &(_handle, idx) in &changed {
            let prop = &self.properties[idx];
            let downgrade_remote_role = self.remote_role_index == Some(idx)
                && flags.net_simulated
                && matches!(current[idx], PropValue::Byte(2));
            let simulated_role = PropValue::Byte(1);
            let live_val = if downgrade_remote_role {
                &simulated_role
            } else {
                &current[idx]
            };
            w.write_int_packed(u32::from(prop.handle));

            if let (PropType::DynamicArray(inner_ty), PropValue::Array(live_items)) = (&prop.ty, live_val) {
                let shadow_items = match &shadow.values[idx] {
                    PropValue::Array(v) => v.as_slice(),
                    _ => &[],
                };
                write_dynamic_array_delta(
                    w,
                    inner_ty,
                    live_items,
                    shadow_items,
                    flags.net_initial,
                    self.do_checksum,
                    pm,
                    cache,
                )?;
            } else {
                write_prop_value(w, &prop.ty, live_val, pm, cache)?;
            }
            shadow.values[idx] = live_val.clone();
        }

        // Terminator handle 0 (`0x02662c65`).
        w.write_int_packed(0);
        if self.do_checksum {
            w.write_u32(REP_CHECKSUM_SENTINEL);
        }
        Ok(changed.len())
    }

    /// Reads a `FRepLayout::SendProperties` delta block, applies updates into `target`, and returns
    /// the names of modified properties plus any `RepNotify` callbacks to fire.
    /// Stock `FRepLayout::ReceiveProperties`
    pub fn receive_properties(
        &self,
        r: &mut BitReader<'_>,
        target: &mut [PropValue],
        pm: &mut PackageMapClient,
        cache: &mut NetGuidCache,
    ) -> Result<ReceivePropertiesResult, String> {
        if target.len() != self.properties.len() {
            return Err(format!(
                "RepLayout {}: target len {} != {}",
                self.class_name,
                target.len(),
                self.properties.len()
            ));
        }
        let has_checksum = r.read_bit()?;
        let mut res = ReceivePropertiesResult::default();

        loop {
            let handle = r.read_int_packed()?;
            if handle == 0 {
                break;
            }
            let Some((idx, prop)) = self.property_by_handle(handle as u16) else {
                return Err(format!("RepLayout {}: unknown handle {handle}", self.class_name));
            };
            let dst_idx = self.swapped_index(idx);
            if let PropType::DynamicArray(inner_ty) = &prop.ty {
                let items = match &mut target[dst_idx] {
                    PropValue::Array(v) => v,
                    other => {
                        *other = PropValue::Array(Vec::new());
                        let PropValue::Array(v) = other else { unreachable!() };
                        v
                    }
                };
                read_dynamic_array_delta(r, inner_ty, items, has_checksum, pm, cache)
                    .map_err(|e| format!("handle {handle} prop {:?}: {e}", prop.name))?;
            } else {
                target[dst_idx] = read_prop_value(r, &prop.ty, pm, cache)
                    .map_err(|e| format!("handle {handle} prop {:?}: {e}", prop.name))?;
            }
            res.changed_properties.push(prop.name.clone());
            if let Some(notify) = &prop.rep_notify {
                res.rep_notifies.push(notify.clone());
            }
        }

        if has_checksum {
            let sentinel = r.read_u32()?;
            if sentinel != REP_CHECKSUM_SENTINEL {
                return Err(format!("RepLayout checksum mismatch: {sentinel:#010x}"));
            }
        }
        Ok(res)
    }

    fn swapped_index(&self, idx: usize) -> usize {
        if Some(idx) == self.role_index {
            self.remote_role_index.unwrap_or(idx)
        } else if Some(idx) == self.remote_role_index {
            self.role_index.unwrap_or(idx)
        } else {
            idx
        }
    }
}

/// How many values of their own handle a list's element has: a plain struct's members each have one.
fn cells(ty: &PropType) -> usize {
    match ty {
        PropType::Struct { fields, .. } => fields.iter().map(|(_, ty)| cells(ty)).sum(),
        _ => 1,
    }
}

/// The `k`th of those, and where its value is kept.
fn cell<'a>(ty: &'a PropType, value: &'a mut PropValue, mut k: usize) -> Option<(&'a PropType, &'a mut PropValue)> {
    let PropType::Struct { fields, .. } = ty else { return (k == 0).then_some((ty, value)) };
    let PropValue::Struct(values) = value else { return None };
    for ((_, ty), value) in fields.iter().zip(values) {
        let n = cells(ty);
        if k < n { return cell(ty, value, k) }
        k -= n;
    }
    None
}

/// Dynamic array delta wire format (`FRepLayout::SendProperties_DynamicArray_r`, `0x02662630`):
/// `u16 ArrayNum`, then `(SerializeIntPacked(elem_index * cells + cell + 1), value)` for every changed
/// value, terminated by `SerializeIntPacked(0)` (and optional checksum sentinel).
#[allow(clippy::too_many_arguments)]
fn write_dynamic_array_delta(
    w: &mut BitWriter,
    inner_ty: &PropType,
    live: &[PropValue],
    shadow: &[PropValue],
    force_all: bool,
    do_checksum: bool,
    pm: &mut PackageMapClient,
    cache: &NetGuidCache,
) -> Result<(), String> {
    let array_num = u16::try_from(live.len()).map_err(|_| "dynamic array exceeds u16::MAX")?;
    w.write_u16(array_num);
    let each = cells(inner_ty);
    for (i, item) in live.iter().enumerate() {
        let (mut item, mut old) = (item.clone(), shadow.get(i).cloned());
        for k in 0..each {
            let (ty, new) = cell(inner_ty, &mut item, k).ok_or("a list's element is not what its type says")?;
            let old = old.as_mut().and_then(|o| cell(inner_ty, o, k)).map(|(_, v)| &*v);
            if !force_all && old.is_some_and(|o| new.net_eq(o)) { continue }
            w.write_int_packed((i * each + k + 1) as u32);
            if let (PropType::DynamicArray(inner), PropValue::Array(new)) = (ty, &*new) {
                let old = if let Some(PropValue::Array(old)) = old { old.as_slice() } else { &[] };
                write_dynamic_array_delta(w, inner, new, old, force_all, do_checksum, pm, cache)?;
            } else {
                write_prop_value(w, ty, new, pm, cache)?;
            }
        }
    }
    w.write_int_packed(0);
    if do_checksum {
        w.write_u32(REP_CHECKSUM_SENTINEL);
    }
    Ok(())
}

fn read_dynamic_array_delta(
    r: &mut BitReader<'_>,
    inner_ty: &PropType,
    target: &mut Vec<PropValue>,
    has_checksum: bool,
    pm: &mut PackageMapClient,
    cache: &mut NetGuidCache,
) -> Result<(), String> {
    let array_num = usize::from(r.read_u16()?);
    if array_num > 4096 {
        return Err(format!("dynamic array length {array_num} exceeds cap"));
    }
    target.resize_with(array_num, || inner_ty.default_value());
    let each = cells(inner_ty).max(1);
    loop {
        let elem_handle = r.read_int_packed()?;
        if elem_handle == 0 {
            break;
        }
        let at = (elem_handle - 1) as usize;
        let len = target.len();
        let (ty, value) = target.get_mut(at / each).and_then(|t| cell(inner_ty, t, at % each))
            .ok_or_else(|| format!("dynamic array handle {elem_handle} out of bounds ({len} of {each})"))?;
        if let (PropType::DynamicArray(inner), PropValue::Array(items)) = (ty, &mut *value) {
            read_dynamic_array_delta(r, inner, items, has_checksum, pm, cache)?;
        } else {
            *value = read_prop_value(r, ty, pm, cache)?;
        }
    }
    if has_checksum {
        let sentinel = r.read_u32()?;
        if sentinel != REP_CHECKSUM_SENTINEL {
            return Err(format!("dynamic array checksum mismatch: {sentinel:#010x}"));
        }
    }
    Ok(())
}

/// Per-connection shadow state for one actor/subobject (`FRepState`).
#[derive(Clone, Debug, Default)]
pub struct RepState {
    pub values: Vec<PropValue>,
}

impl RepState {
    pub fn new(layout: &RepLayout) -> Self {
        Self { values: layout.default_values() }
    }

    pub fn ensure_initialized(&mut self, layout: &RepLayout) {
        if self.values.len() != layout.properties.len() {
            self.values = layout.default_values();
        }
    }
}

/// Outcome of applying an incoming `FRepLayout` delta.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceivePropertiesResult {
    pub changed_properties: Vec<String>,
    pub rep_notifies: Vec<String>,
}

/// Fluent builder for programmatic / native C++ class [`RepLayout`] definitions.
pub struct RepLayoutBuilder {
    class_name: String,
    properties: Vec<RepProperty>,
    do_checksum: bool,
}

impl RepLayoutBuilder {
    pub fn do_checksum(mut self, enabled: bool) -> Self {
        self.do_checksum = enabled;
        self
    }

    pub fn add(
        &mut self,
        name: impl Into<String>,
        ty: PropType,
        condition: LifetimeCondition,
        rep_notify: Option<String>,
    ) -> &mut Self {
        self.add_with_index(name, 0, ty, condition, rep_notify)
    }

    pub fn add_with_index(
        &mut self,
        name: impl Into<String>,
        array_index: u32,
        ty: PropType,
        condition: LifetimeCondition,
        rep_notify: Option<String>,
    ) -> &mut Self {
        let handle = (self.properties.len() + 1) as u16;
        self.add_with_handle(handle, name, array_index, ty, condition, rep_notify)
    }

    /// Adds a replicated property with an explicit stock UE 4.5 `FRepLayout` 1-based wire handle
    /// (`handle = 0` marks a local-only metadata slot never transmitted on the wire).
    pub fn add_with_handle(
        &mut self,
        handle: u16,
        name: impl Into<String>,
        array_index: u32,
        ty: PropType,
        condition: LifetimeCondition,
        rep_notify: Option<String>,
    ) -> &mut Self {
        self.properties.push(RepProperty {
            handle,
            name: name.into(),
            array_index,
            ty,
            condition,
            rep_notify,
        });
        self
    }

    pub fn build(self) -> RepLayout {
        let mut by_name = HashMap::with_capacity(self.properties.len());
        let mut by_handle = HashMap::with_capacity(self.properties.len());
        let mut role_index = None;
        let mut remote_role_index = None;
        for (i, p) in self.properties.iter().enumerate() {
            by_name.insert(p.name.clone(), i);
            if p.handle != 0 {
                by_handle.insert(p.handle, i);
            }
            if p.name.eq_ignore_ascii_case("Role") {
                role_index = Some(i);
            } else if p.name.eq_ignore_ascii_case("RemoteRole") {
                remote_role_index = Some(i);
            }
        }
        RepLayout {
            class_name: self.class_name,
            properties: self.properties,
            by_name,
            by_handle,
            role_index,
            remote_role_index,
            do_checksum: self.do_checksum,
        }
    }
}

// ---------------------------------------------------------------------------
// RPC Reflection, ClassNetCache & Dispatch
// ---------------------------------------------------------------------------

/// Native parent-class candidates for cooked Blueprint subclasses that have no
/// `gen_layouts` spec entry (e.g. `WeapFists_C` -> `ShooterWeapon`).
fn blueprint_parent_candidates(class_name: &str) -> Vec<&'static str> {
    let lower = class_name.to_ascii_lowercase();
    let mut out = Vec::new();
    if lower.starts_with("weap") || lower.contains("weapon") {
        out.push("ShooterWeapon");
    }
    if lower.contains("primalstructure") || lower.contains("structure") {
        out.push("PrimalStructure");
    }
    if lower.contains("playercontroller") {
        out.push("ShooterPlayerController");
    }
    if lower.contains("playerpawn") || lower.contains("shootercharacter") {
        out.push("ShooterCharacter");
    }
    if lower.contains("dino") || lower.contains("character_bp") {
        out.push("Dino_Character_BP_C");
    }
    out
}

// ---------------------------------------------------------------------------
// Helpers for `ark-package` reflection extraction
// ---------------------------------------------------------------------------

fn read_export_field(pkg: &Package, raw_file: &[u8], export_1based: PackageIndex) -> Result<Field, String> {
    let idx = usize::try_from(export_1based - 1).map_err(|_| format!("bad export index {export_1based}"))?;
    let exp = pkg.exports.get(idx).ok_or_else(|| format!("export {export_1based} missing"))?;
    let layout = pkg
        .layout(exp)
        .ok_or_else(|| format!("export {} ({}) has no field layout", pkg.name(exp.object_name), pkg.class_of(exp)))?;
    let start = usize::try_from(exp.serial_offset).map_err(|_| "negative serial_offset")?;
    let len = usize::try_from(exp.serial_size).map_err(|_| "negative serial_size")?;
    let end = start.checked_add(len).filter(|&e| e <= raw_file.len()).ok_or("export slice out of bounds")?;
    let body = pkg.read_body(&raw_file[start..end], exp.class, exp.object_flags)?;
    fields::read_field(body.native, layout)
}

/// Read an imported Blueprint struct in the order of the UStruct child
/// chain. Reject partial schemas and unsupported layouts before generation.
pub fn cooked_scalar_struct(pkg: &Package, bytes: &[u8], name: &str) -> Result<PropType, String> {
    let mut exports = pkg.exports.iter().enumerate().filter(|(_, e)| {
        pkg.class_of(e) == "UserDefinedStruct" && pkg.name(e.object_name) == name && e.outer == 0
    });
    let (idx, _) = exports.next().ok_or("missing user struct")?;
    if exports.next().is_some() {
        return Err(format!("ambiguous struct {name}"));
    }
    let owner = (idx + 1) as i32;
    let Field::ScriptStruct { st, .. } = read_export_field(pkg, bytes, owner)? else {
        return Err(format!("not a struct {name}"));
    };
    if st.super_struct != 0 {
        return Err(format!("inherited struct {name}"));
    }
    let mut fields = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cur = st.children;
    while cur != 0 {
        if cur < 0 || !seen.insert(cur) {
            return Err(format!("invalid child chain in {name}"));
        }
        let e = pkg.exports.get((cur - 1) as usize).ok_or("missing struct child")?;
        let kind = pkg.class_of(e);
        if e.outer != owner || !matches!(kind.as_str(),
            "IntProperty" | "FloatProperty" | "BoolProperty" | "StrProperty" | "ClassProperty" | "ObjectProperty")
        {
            return Err(format!("unsupported {name} field {kind}"));
        }
        let Field::Property { next, array_dim: 1, flags, extra, .. } = read_export_field(pkg, bytes, cur)? else {
            return Err(format!("unsupported field in {name}"));
        };
        if flags & cpf::REP_SKIP == 0 {
            fields.push((pkg.name(e.object_name), prop_type_from_package(pkg, bytes, &kind, extra)?));
        }
        cur = next;
    }
    if fields.is_empty() || pkg.exports.iter().filter(|e| e.outer == owner).count() != seen.len() {
        return Err(format!("incomplete struct {name}"));
    }
    Ok(PropType::Struct { name: name.into(), fields })
}

fn extract_function_params(
    pkg: &Package,
    raw_file: &[u8],
    first_child: PackageIndex,
) -> Result<Vec<(String, PropType)>, String> {
    let mut params = Vec::new();
    let mut cur = first_child;
    let mut guard = 0usize;
    while cur > 0 && guard < 256 {
        guard += 1;
        let exp = pkg
            .exports
            .get((cur - 1) as usize)
            .ok_or_else(|| format!("param export {cur} out of range"))?;
        let pname = pkg.name(exp.object_name);
        let pclass = pkg.class_of(exp);
        let field = read_export_field(pkg, raw_file, cur)?;
        match field {
            Field::Property { next, flags, extra, .. } => {
                if (flags & cpf::PARM) != 0 && (flags & cpf::RETURN_PARM) == 0 {
                    let ty = prop_type_from_package(pkg, raw_file, &pclass, extra)?;
                    params.push((pname, ty));
                }
                cur = next;
            }
            Field::Function { st, .. } | Field::ScriptStruct { st, .. } => cur = st.next,
            Field::Class(c) => cur = c.st.next,
            Field::Enum { next, .. } => cur = next,
        }
    }
    Ok(params)
}

fn prop_type_from_package(
    pkg: &Package,
    raw_file: &[u8],
    prop_class: &str,
    extra: PropertyExtra,
) -> Result<PropType, String> {
    Ok(match prop_class {
        "BoolProperty" => PropType::Bool,
        "ByteProperty" => match extra {
            PropertyExtra::Object(enum_ref) if enum_ref > 0 => {
                if let Ok(Field::Enum { names, .. }) = read_export_field(pkg, raw_file, enum_ref) {
                    PropType::Enum { max_value: names.len().max(1) as u32 }
                } else {
                    PropType::Byte
                }
            }
            _ => PropType::Byte,
        },
        "Int8Property" => PropType::Int8,
        "Int16Property" => PropType::Int16,
        "IntProperty" => PropType::Int32,
        "Int64Property" => PropType::Int64,
        "UInt16Property" => PropType::UInt16,
        "UInt32Property" => PropType::UInt32,
        "UInt64Property" => PropType::UInt64,
        "FloatProperty" => PropType::Float,
        "DoubleProperty" => PropType::Double,
        "NameProperty" => PropType::Name,
        "StrProperty" | "TextProperty" => PropType::Str,
        "ObjectProperty"
        | "WeakObjectProperty"
        | "LazyObjectProperty"
        | "AssetObjectProperty"
        | "InterfaceProperty"
        | "ClassProperty"
        | "AssetClassProperty" => PropType::Object,
        "StructProperty" => {
            let struct_name = match extra {
                PropertyExtra::Object(idx) if idx < 0 => pkg
                    .imports
                    .get((-idx - 1) as usize)
                    .map(|i| pkg.name(i.object_name))
                    .unwrap_or_default(),
                PropertyExtra::Object(idx) if idx > 0 => pkg
                    .exports
                    .get((idx - 1) as usize)
                    .map(|e| pkg.name(e.object_name))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            match struct_name.as_str() {
                "Vector" => PropType::Vector,
                "Vector_NetQuantize" => PropType::QuantizeVector(VectorQuantize::Whole),
                "Vector_NetQuantize10" => PropType::QuantizeVector(VectorQuantize::Tenth),
                "Vector_NetQuantize100" => PropType::QuantizeVector(VectorQuantize::Hundredth),
                "Rotator" => PropType::Rotator { short_precision: true },
                "RepMovement" => PropType::RepMovement,
                _ => {
                    // For user/blueprint structs exported in the same package, walk child properties.
                    let mut fields = Vec::new();
                    if let PropertyExtra::Object(idx) = extra
                        && idx > 0
                        && let Ok(Field::ScriptStruct { st, .. }) = read_export_field(pkg, raw_file, idx)
                    {
                        let mut cur = st.children;
                        let mut guard = 0;
                        while cur > 0 && guard < 128 {
                            guard += 1;
                            if let Some(ce) = pkg.exports.get((cur - 1) as usize) {
                                let cname = pkg.name(ce.object_name);
                                let ccls = pkg.class_of(ce);
                                if let Ok(Field::Property { next, extra: ce_extra, .. }) =
                                    read_export_field(pkg, raw_file, cur)
                                {
                                    if let Ok(fty) = prop_type_from_package(pkg, raw_file, &ccls, ce_extra) {
                                        fields.push((cname, fty));
                                    }
                                    cur = next;
                                    continue;
                                }
                            }
                            break;
                        }
                    }
                    if fields.is_empty() {
                        // Stage 142: fall back to the PDB-verified stock schemas
                        // instead of an empty-field struct (silent 0-bit encode).
                        crate::gen_layouts::resolve_struct_type(&struct_name)
                            .unwrap_or(PropType::Struct { name: struct_name, fields })
                    } else {
                        PropType::Struct { name: struct_name, fields }
                    }
                }
            }
        }
        "ArrayProperty" => match extra {
            PropertyExtra::Object(inner_idx) if inner_idx > 0 => {
                let inner_exp = pkg
                    .exports
                    .get((inner_idx - 1) as usize)
                    .ok_or_else(|| format!("array inner export {inner_idx} missing"))?;
                let inner_cls = pkg.class_of(inner_exp);
                let Field::Property { extra: inner_extra, .. } = read_export_field(pkg, raw_file, inner_idx)? else {
                    return Err("ArrayProperty inner is not a Property".into());
                };
                let inner_ty = prop_type_from_package(pkg, raw_file, &inner_cls, inner_extra)?;
                PropType::DynamicArray(Box::new(inner_ty))
            }
            _ => PropType::DynamicArray(Box::new(PropType::Byte)),
        },
        other => return Err(format!("unsupported replicated property class {other}")),
    })
}

/// Ensures `Layout` import is used cleanly across crate builds.
pub fn is_property_layout(layout: Layout) -> bool {
    matches!(layout, Layout::Property(_))
}


mod rpc;
pub use rpc::*;

#[cfg(test)]
mod tests;
