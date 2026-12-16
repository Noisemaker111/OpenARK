//! UE 4.5 `FRepLayout` property delta replication, shadow state, dynamic array deltas,
//! lifetime conditions, `RepNotify` tracking, and RPC parameter serialization.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `FRepLayout::SendProperties` (`0x02662bb0`): 1-bit `bDoChecksum`, changed 1-based handles via
//!   `SerializeIntPacked`, terminating `0` handle, optional `0xABADF00D` debug checksum.
//! - `FRepLayout::SendProperties_DynamicArray_r` (`0x02662630`): `u16` array length (`r8d = 2`),
//!   1-based changed element indices via `SerializeIntPacked`, element value / sub-deltas,
//!   terminating `0` handle.
//! - `FRepLayout::SendPropertiesForRPC` (`0x02666540`): bools written directly (1 bit, no presence
//!   flag); non-bools write 1-bit `bNonDefault` followed by value when non-default.
//! - `FRepLayout::InitFromFunction` (`0x02665dc0`): includes parameters where
//!   `(PropertyFlags & (CPF_Parm | CPF_ReturnParm)) == CPF_Parm` (`0x480 == 0x80`).
//! - Builds layouts directly from `ark_package::Package` cooked class/function reflection metadata.

use std::collections::HashMap;

use ark_package::fields::{self, Field, PropertyExtra};
use ark_package::{Package, PackageIndex};

use crate::bitstream::{BitError, BitReader, BitWriter, NetName, RepMovement, Rotator, Vec3};
use crate::net_guid::{NetGuidCache, NetworkGuid, PackageMap};

/// UE 4.5 `EPropertyFlags` bits verified against `ShooterGameServer.pdb`.
pub mod cpf {
    pub const NET: u64 = 0x0000_0000_0000_0020;
    pub const PARM: u64 = 0x0000_0000_0000_0080;
    pub const OUT_PARM: u64 = 0x0000_0000_0000_0100;
    pub const RETURN_PARM: u64 = 0x0000_0000_0000_0400;
    pub const REP_NOTIFY: u64 = 0x0000_0001_0000_0000;
    pub const REP_SKIP: u64 = 0x0000_0080_0000_0000;
}

/// UE 4.5 `EFunctionFlags` bits verified against `ShooterGameServer.pdb`.
pub mod func_flags {
    pub const NET_RELIABLE: u32 = 0x0000_0020;
    pub const NET: u32 = 0x0000_0040;
    pub const NET_MULTICAST: u32 = 0x0000_4000;
    pub const NET_VALIDATE: u32 = 0x0008_0000;
    pub const NET_SERVER: u32 = 0x0020_0000;
    pub const NET_CLIENT: u32 = 0x0100_0000;
}

/// Debug sentinel written by `FRepLayout::SendProperties` when `do_checksum == true` (`0x02662c88`).
pub const REP_CHECKSUM_SENTINEL: u32 = 0xABAD_F00D;

/// UE 4.5 `ELifetimeCondition` controlling when a replicated property is sent to a connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum LifetimeCondition {
    #[default]
    None = 0,
    InitialOnly = 1,
    OwnerOnly = 2,
    SkipOwner = 3,
    SimulatedOnly = 4,
    AutonomousOnly = 5,
    SimulatedOrPhysics = 6,
    InitialOrOwner = 7,
    Custom = 8,
    ReplayOrOwner = 9,
    ReplayOnly = 10,
    SimulatedOnlyNoReplay = 11,
    SimulatedOrPhysicsNoReplay = 12,
    SkipReplay = 13,
}

/// Per-connection replication context (`FReplicationFlags`) evaluated against [`LifetimeCondition`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicationFlags {
    pub is_initial: bool,
    pub is_net_owner: bool,
    pub is_simulated_proxy: bool,
    pub is_autonomous_proxy: bool,
    pub is_rep_physics: bool,
    pub is_replay: bool,
}

impl LifetimeCondition {
    /// Returns true if a property with this condition should replicate under `flags`.
    pub fn matches(self, flags: &ReplicationFlags) -> bool {
        match self {
            Self::None | Self::Custom => true,
            Self::InitialOnly => flags.is_initial,
            Self::OwnerOnly => flags.is_net_owner,
            Self::SkipOwner => !flags.is_net_owner,
            Self::SimulatedOnly => flags.is_simulated_proxy,
            Self::AutonomousOnly => flags.is_autonomous_proxy,
            Self::SimulatedOrPhysics => flags.is_simulated_proxy || flags.is_rep_physics,
            Self::InitialOrOwner => flags.is_initial || flags.is_net_owner,
            Self::ReplayOrOwner => flags.is_replay || flags.is_net_owner,
            Self::ReplayOnly => flags.is_replay,
            Self::SimulatedOnlyNoReplay => flags.is_simulated_proxy && !flags.is_replay,
            Self::SimulatedOrPhysicsNoReplay => (flags.is_simulated_proxy || flags.is_rep_physics) && !flags.is_replay,
            Self::SkipReplay => !flags.is_replay,
        }
    }
}

/// Wire type of one `FRepLayoutCmd` leaf or container property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepPropertyType {
    Bool,
    Byte,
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
    VectorQuantize,
    VectorQuantize10,
    VectorQuantize100,
    Rotator,
    RotatorQuantize,
    RepMovement,
    Struct(Vec<RepFieldSpec>),
    DynamicArray(Box<RepPropertyType>),
}

/// Reflection metadata for one replicated property or struct field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepFieldSpec {
    pub name: String,
    pub ty: RepPropertyType,
    pub condition: LifetimeCondition,
    pub rep_notify: Option<String>,
    pub array_dim: usize,
}

impl RepFieldSpec {
    pub fn simple(name: impl Into<String>, ty: RepPropertyType) -> Self {
        Self {
            name: name.into(),
            ty,
            condition: LifetimeCondition::None,
            rep_notify: None,
            array_dim: 1,
        }
    }

    pub fn with_condition(mut self, condition: LifetimeCondition) -> Self {
        self.condition = condition;
        self
    }

    pub fn with_rep_notify(mut self, func: impl Into<String>) -> Self {
        self.rep_notify = Some(func.into());
        self
    }

    pub fn with_array_dim(mut self, dim: usize) -> Self {
        self.array_dim = dim.max(1);
        self
    }
}

/// Runtime value of a replicated property or RPC parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum RepValue {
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
    Rotator(Rotator),
    RepMovement(RepMovement),
    Struct(Vec<RepValue>),
    Array(Vec<RepValue>),
}

impl RepPropertyType {
    /// Zero/default value matching UE 4.5 `UProperty::InitializeValue` (used for RPC zero-omission and shadow init).
    pub fn default_value(&self) -> RepValue {
        match self {
            Self::Bool => RepValue::Bool(false),
            Self::Byte => RepValue::Byte(0),
            Self::Int8 => RepValue::Int8(0),
            Self::Int16 => RepValue::Int16(0),
            Self::Int32 => RepValue::Int32(0),
            Self::Int64 => RepValue::Int64(0),
            Self::UInt16 => RepValue::UInt16(0),
            Self::UInt32 => RepValue::UInt32(0),
            Self::UInt64 => RepValue::UInt64(0),
            Self::Float => RepValue::Float(0.0),
            Self::Double => RepValue::Double(0.0),
            Self::Name => RepValue::Name(NetName::new("None")),
            Self::Str => RepValue::Str(String::new()),
            Self::Object => RepValue::Object(NetworkGuid::INVALID),
            Self::Vector | Self::VectorQuantize | Self::VectorQuantize10 | Self::VectorQuantize100 => {
                RepValue::Vector(Vec3::ZERO)
            }
            Self::Rotator | Self::RotatorQuantize => RepValue::Rotator(Rotator::ZERO),
            Self::RepMovement => RepValue::RepMovement(RepMovement::default()),
            Self::Struct(fields) => RepValue::Struct(fields.iter().map(|f| f.ty.default_value()).collect()),
            Self::DynamicArray(_) => RepValue::Array(Vec::new()),
        }
    }

    /// Serializes a single value matching UE 4.5 `UProperty::NetSerializeItem`.
    pub fn write_value(
        &self,
        val: &RepValue,
        w: &mut BitWriter,
        pmap: &mut PackageMap,
        cache: &NetGuidCache,
    ) -> Result<(), BitError> {
        match (self, val) {
            (Self::Bool, RepValue::Bool(b)) => w.write_bit(*b),
            (Self::Byte, RepValue::Byte(v)) => w.write_u8(*v),
            (Self::Int8, RepValue::Int8(v)) => w.write_i8(*v),
            (Self::Int16, RepValue::Int16(v)) => w.write_i16(*v),
            (Self::Int32, RepValue::Int32(v)) => w.write_i32(*v),
            (Self::Int64, RepValue::Int64(v)) => w.write_i64(*v),
            (Self::UInt16, RepValue::UInt16(v)) => w.write_u16(*v),
            (Self::UInt32, RepValue::UInt32(v)) => w.write_u32(*v),
            (Self::UInt64, RepValue::UInt64(v)) => w.write_u64(*v),
            (Self::Float, RepValue::Float(v)) => w.write_f32(*v),
            (Self::Double, RepValue::Double(v)) => w.write_f64(*v),
            (Self::Name, RepValue::Name(n)) => w.write_fname(n),
            (Self::Str, RepValue::Str(s)) => w.write_fstring(s),
            (Self::Object, RepValue::Object(g)) => pmap.write_object(w, cache, *g),
            (Self::Vector, RepValue::Vector(v)) => w.write_vector(*v),
            (Self::VectorQuantize, RepValue::Vector(v)) => w.write_packed_vector::<1, 20>(*v),
            (Self::VectorQuantize10, RepValue::Vector(v)) => w.write_packed_vector::<10, 24>(*v),
            (Self::VectorQuantize100, RepValue::Vector(v)) => w.write_packed_vector::<100, 30>(*v),
            (Self::Rotator, RepValue::Rotator(r)) => w.write_rotator_compressed(*r),
            (Self::RotatorQuantize, RepValue::Rotator(r)) => w.write_rotator_net_quantize(*r),
            (Self::RepMovement, RepValue::RepMovement(m)) => w.write_rep_movement(m),
            (Self::Struct(fields), RepValue::Struct(vals)) => {
                if fields.len() != vals.len() {
                    return Err(BitError::InvalidData("struct field count mismatch".into()));
                }
                for (f, v) in fields.iter().zip(vals) {
                    f.ty.write_value(v, w, pmap, cache)?;
                }
            }
            (Self::DynamicArray(elem_ty), RepValue::Array(items)) => {
                // Full array serialization (used inside RPC params): u16 length + each element.
                let len = u16::try_from(items.len()).map_err(|_| BitError::Overflow("array len u16"))?;
                w.write_u16(len);
                for item in items {
                    elem_ty.write_value(item, w, pmap, cache)?;
                }
            }
            _ => return Err(BitError::InvalidData(format!("type/value mismatch: {self:?} vs {val:?}"))),
        }
        Ok(())
    }

    /// Reads a single value matching UE 4.5 `UProperty::NetSerializeItem`.
    pub fn read_value(
        &self,
        r: &mut BitReader<'_>,
        pmap: &mut PackageMap,
        cache: &mut NetGuidCache,
    ) -> Result<RepValue, BitError> {
        Ok(match self {
            Self::Bool => RepValue::Bool(r.read_bit()?),
            Self::Byte => RepValue::Byte(r.read_u8()?),
            Self::Int8 => RepValue::Int8(r.read_i8()?),
            Self::Int16 => RepValue::Int16(r.read_i16()?),
            Self::Int32 => RepValue::Int32(r.read_i32()?),
            Self::Int64 => RepValue::Int64(r.read_i64()?),
            Self::UInt16 => RepValue::UInt16(r.read_u16()?),
            Self::UInt32 => RepValue::UInt32(r.read_u32()?),
            Self::UInt64 => RepValue::UInt64(r.read_u64()?),
            Self::Float => RepValue::Float(r.read_f32()?),
            Self::Double => RepValue::Double(r.read_f64()?),
            Self::Name => RepValue::Name(r.read_fname()?),
            Self::Str => RepValue::Str(r.read_fstring()?),
            Self::Object => RepValue::Object(pmap.read_object(r, cache)?),
            Self::Vector => RepValue::Vector(r.read_vector()?),
            Self::VectorQuantize => RepValue::Vector(r.read_packed_vector::<1, 20>()?),
            Self::VectorQuantize10 => RepValue::Vector(r.read_packed_vector::<10, 24>()?),
            Self::VectorQuantize100 => RepValue::Vector(r.read_packed_vector::<100, 30>()?),
            Self::Rotator => RepValue::Rotator(r.read_rotator_compressed()?),
            Self::RotatorQuantize => RepValue::Rotator(r.read_rotator_net_quantize()?),
            Self::RepMovement => RepValue::RepMovement(r.read_rep_movement()?),
            Self::Struct(fields) => {
                let mut vals = Vec::with_capacity(fields.len());
                for f in fields {
                    vals.push(f.ty.read_value(r, pmap, cache)?);
                }
                RepValue::Struct(vals)
            }
            Self::DynamicArray(elem_ty) => {
                let len = r.read_u16()? as usize;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(elem_ty.read_value(r, pmap, cache)?);
                }
                RepValue::Array(items)
            }
        })
    }
}

/// One compiled command inside [`RepLayout`] (`FRepLayoutCmd`, 1-based `relative_handle`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepCmd {
    /// 1-based handle written on the wire via `SerializeIntPacked`.
    pub handle: u16,
    pub name: String,
    pub array_index: usize,
    pub ty: RepPropertyType,
    pub condition: LifetimeCondition,
    pub rep_notify: Option<String>,
}

/// Compiled `FRepLayout` for a UE 4.5 class (properties) or function (RPC parameters).
#[derive(Clone, Debug)]
pub struct RepLayout {
    pub owner_name: String,
    pub cmds: Vec<RepCmd>,
    by_name: HashMap<(String, usize), usize>,
}

impl RepLayout {
    /// Builds a [`RepLayout`] from an explicit list of [`RepFieldSpec`]s.
    pub fn new(owner_name: impl Into<String>, specs: Vec<RepFieldSpec>) -> Self {
        let mut cmds = Vec::new();
        let mut by_name = HashMap::new();
        let mut handle = 1u16;
        for spec in specs {
            for idx in 0..spec.array_dim.max(1) {
                let pos = cmds.len();
                by_name.insert((spec.name.clone(), idx), pos);
                cmds.push(RepCmd {
                    handle,
                    name: spec.name.clone(),
                    array_index: idx,
                    ty: spec.ty.clone(),
                    condition: spec.condition,
                    rep_notify: spec.rep_notify.clone(),
                });
                handle += 1;
            }
        }
        Self { owner_name: owner_name.into(), cmds, by_name }
    }

    /// Builds an object class [`RepLayout`] directly from an `ark_package::Package` class export
    /// (`Field::Class`), collecting every `CPF_Net` property (excluding `CPF_RepSkip`) across its
    /// `Children` -> `Next` chain (and any in-package `SuperStruct` parents).
    pub fn from_package_class(pkg: &Package, raw_pkg_bytes: &[u8], class_export_1based: PackageIndex) -> Result<Self, String> {
        let specs = collect_class_rep_specs(pkg, raw_pkg_bytes, class_export_1based)?;
        let owner_name = export_name(pkg, class_export_1based)?;
        Ok(Self::new(owner_name, specs))
    }

    /// Builds an RPC function parameter [`RepLayout`] directly from an `ark_package::Package`
    /// `Field::Function` export, matching `FRepLayout::InitFromFunction` (`0x02665dc0`:
    /// `(flags & (CPF_Parm | CPF_ReturnParm)) == CPF_Parm`).
    pub fn from_package_function(pkg: &Package, raw_pkg_bytes: &[u8], func_export_1based: PackageIndex) -> Result<Self, String> {
        let field = decode_export_field(pkg, raw_pkg_bytes, func_export_1based)?;
        let Field::Function { st, .. } = field else {
            return Err(format!("export {func_export_1based} is not a UFunction"));
        };
        let specs = collect_chain_properties(pkg, raw_pkg_bytes, st.children, |flags| {
            (flags & (cpf::PARM | cpf::RETURN_PARM)) == cpf::PARM
        })?;
        let owner_name = export_name(pkg, func_export_1based)?;
        Ok(Self::new(owner_name, specs))
    }

    pub fn index_of(&self, name: &str, array_index: usize) -> Option<usize> {
        self.by_name.get(&(name.to_string(), array_index)).copied()
    }

    /// Creates a fresh zero/default state vector aligned with `self.cmds`.
    pub fn default_state(&self) -> Vec<RepValue> {
        self.cmds.iter().map(|c| c.ty.default_value()).collect()
    }

    /// Creates a per-connection shadow state initialized to defaults.
    pub fn new_shadow_state(&self) -> RepShadowState {
        RepShadowState {
            shadow: self.default_state(),
            unacked_changes: HashMap::new(),
            dirty_override: Vec::new(),
        }
    }

    /// Compares `current` against `shadow_state`, writes delta changes matching UE 4.5
    /// `FRepLayout::SendProperties` (`0x02662bb0`), updates shadow state, and returns the list
    /// of changed command indices (empty if nothing changed, in which case nothing is written).
    pub fn send_properties(
        &self,
        current: &[RepValue],
        shadow_state: &mut RepShadowState,
        flags: &ReplicationFlags,
        w: &mut BitWriter,
        pmap: &mut PackageMap,
        cache: &NetGuidCache,
        do_checksum: bool,
    ) -> Result<Vec<usize>, BitError> {
        if current.len() != self.cmds.len() || shadow_state.shadow.len() != self.cmds.len() {
            return Err(BitError::InvalidData("state length does not match RepLayout".into()));
        }

        // Determine which commands changed or were NACKed in a lost packet.
        let mut changed_indices = Vec::new();
        for (idx, cmd) in self.cmds.iter().enumerate() {
            if !cmd.condition.matches(flags) {
                continue;
            }
            let force_resend = shadow_state.dirty_override.contains(&idx);
            let differs = current[idx] != shadow_state.shadow[idx];
            if differs || force_resend {
                changed_indices.push(idx);
            }
        }
        if changed_indices.is_empty() {
            return Ok(Vec::new());
        }

        // FRepLayout::SendProperties (`0x02662c1d`): 1-bit bDoChecksum.
        w.write_bit(do_checksum);

        for &idx in &changed_indices {
            let cmd = &self.cmds[idx];
            // Write 1-based RelativeHandle via SerializeIntPacked.
            w.write_packed_u32(u32::from(cmd.handle));
            match (&cmd.ty, &current[idx], &shadow_state.shadow[idx]) {
                (RepPropertyType::DynamicArray(elem_ty), RepValue::Array(cur_arr), RepValue::Array(sh_arr)) => {
                    // FRepLayout::SendProperties_DynamicArray_r (`0x02662630`):
                    // u16 length, then 1-based changed element indices + values, terminated by 0.
                    let len = u16::try_from(cur_arr.len()).map_err(|_| BitError::Overflow("dynamic array u16"))?;
                    w.write_u16(len);
                    let force_all = shadow_state.dirty_override.contains(&idx);
                    for (elem_idx, cur_elem) in cur_arr.iter().enumerate() {
                        let changed = force_all || sh_arr.get(elem_idx).is_none_or(|old| old != cur_elem);
                        if changed {
                            w.write_packed_u32((elem_idx + 1) as u32);
                            elem_ty.write_value(cur_elem, w, pmap, cache)?;
                        }
                    }
                    // Terminating 0 handle ends the dynamic array element list.
                    w.write_packed_u32(0);
                }
                _ => {
                    cmd.ty.write_value(&current[idx], w, pmap, cache)?;
                }
            }
            shadow_state.shadow[idx] = current[idx].clone();
        }

        // Terminating 0 handle ends the property list (`0x02662c6d`).
        w.write_packed_u32(0);
        if do_checksum {
            w.write_u32(REP_CHECKSUM_SENTINEL);
        }

        shadow_state.dirty_override.retain(|i| !changed_indices.contains(i));
        Ok(changed_indices)
    }

    /// Decodes a property delta written by [`RepLayout::send_properties`], applies updates to `target`,
    /// and returns the names of any triggered `RepNotify` functions.
    pub fn receive_properties(
        &self,
        target: &mut [RepValue],
        r: &mut BitReader<'_>,
        pmap: &mut PackageMap,
        cache: &mut NetGuidCache,
    ) -> Result<Vec<String>, BitError> {
        if target.len() != self.cmds.len() {
            return Err(BitError::InvalidData("target state length does not match RepLayout".into()));
        }
        let do_checksum = r.read_bit()?;
        let mut rep_notifies = Vec::new();

        loop {
            let handle = r.read_packed_u32()?;
            if handle == 0 {
                break;
            }
            let cmd_idx = usize::try_from(handle - 1)
                .ok()
                .filter(|&i| i < self.cmds.len())
                .ok_or_else(|| BitError::InvalidData(format!("unknown RepLayout handle {handle}")))?;
            let cmd = &self.cmds[cmd_idx];

            let old_val = target[cmd_idx].clone();
            match &cmd.ty {
                RepPropertyType::DynamicArray(elem_ty) => {
                    let new_len = r.read_u16()? as usize;
                    let arr = match &mut target[cmd_idx] {
                        RepValue::Array(v) => v,
                        slot => {
                            *slot = RepValue::Array(Vec::new());
                            let RepValue::Array(v) = slot else { unreachable!() };
                            v
                        }
                    };
                    arr.resize_with(new_len, || elem_ty.default_value());
                    loop {
                        let elem_handle = r.read_packed_u32()?;
                        if elem_handle == 0 {
                            break;
                        }
                        let elem_idx = (elem_handle - 1) as usize;
                        if elem_idx >= arr.len() {
                            return Err(BitError::InvalidData(format!(
                                "dynamic array element handle {elem_handle} out of bounds (len {})",
                                arr.len()
                            )));
                        }
                        arr[elem_idx] = elem_ty.read_value(r, pmap, cache)?;
                    }
                }
                ty => {
                    target[cmd_idx] = ty.read_value(r, pmap, cache)?;
                }
            }

            if let Some(notify) = &cmd.rep_notify {
                if target[cmd_idx] != old_val && !rep_notifies.contains(notify) {
                    rep_notifies.push(notify.clone());
                }
            }
        }

        if do_checksum {
            let got = r.read_u32()?;
            if got != REP_CHECKSUM_SENTINEL {
                return Err(BitError::InvalidData(format!(
                    "RepLayout checksum mismatch: expected {REP_CHECKSUM_SENTINEL:#x}, got {got:#x}"
                )));
            }
        }
        Ok(rep_notifies)
    }

    /// Serializes RPC function parameters matching `FRepLayout::SendPropertiesForRPC` (`0x02666540`):
    /// - `Bool` parameters write 1 bit directly (no presence flag).
    /// - All other parameters write 1 bit `bNonDefault` (`0` = default/zero, `1` = value follows).
    pub fn send_rpc_params(
        &self,
        params: &[RepValue],
        w: &mut BitWriter,
        pmap: &mut PackageMap,
        cache: &NetGuidCache,
    ) -> Result<(), BitError> {
        if params.len() != self.cmds.len() {
            return Err(BitError::InvalidData("RPC param count mismatch".into()));
        }
        for (cmd, val) in self.cmds.iter().zip(params) {
            if cmd.ty == RepPropertyType::Bool {
                cmd.ty.write_value(val, w, pmap, cache)?;
            } else {
                let is_default = *val == cmd.ty.default_value();
                w.write_bit(!is_default);
                if !is_default {
                    cmd.ty.write_value(val, w, pmap, cache)?;
                }
            }
        }
        Ok(())
    }

    /// Deserializes RPC function parameters matching `FRepLayout::ReceivePropertiesForRPC` (`0x02666670`).
    pub fn receive_rpc_params(
        &self,
        r: &mut BitReader<'_>,
        pmap: &mut PackageMap,
        cache: &mut NetGuidCache,
    ) -> Result<Vec<RepValue>, BitError> {
        let mut out = Vec::with_capacity(self.cmds.len());
        for cmd in &self.cmds {
            if cmd.ty == RepPropertyType::Bool {
                out.push(cmd.ty.read_value(r, pmap, cache)?);
            } else if r.read_bit()? {
                out.push(cmd.ty.read_value(r, pmap, cache)?);
            } else {
                out.push(cmd.ty.default_value());
            }
        }
        Ok(out)
    }
}

/// Per-connection shadow state (`FRepState`) for one replicated actor/subobject.
#[derive(Clone, Debug)]
pub struct RepShadowState {
    pub shadow: Vec<RepValue>,
    /// Changed command indices sent in each in-flight packet ID (for packet-loss re-replication).
    unacked_changes: HashMap<i32, Vec<usize>>,
    /// Command indices NACKed from lost packets that must be re-sent on the next replication pass.
    dirty_override: Vec<usize>,
}

impl RepShadowState {
    /// Records that `changed_cmds` were sent in `packet_id`.
    pub fn track_packet(&mut self, packet_id: i32, changed_cmds: Vec<usize>) {
        if !changed_cmds.is_empty() {
            self.unacked_changes.entry(packet_id).or_default().extend(changed_cmds);
        }
    }

    /// Clears tracking when `packet_id` is acknowledged.
    pub fn on_packet_acked(&mut self, packet_id: i32) {
        self.unacked_changes.remove(&packet_id);
    }

    /// Re-queues properties whose packet was lost (NACKed) so the next `send_properties` resends them.
    pub fn on_packet_nacked(&mut self, packet_id: i32) {
        if let Some(cmds) = self.unacked_changes.remove(&packet_id) {
            for idx in cmds {
                if !self.dirty_override.contains(&idx) {
                    self.dirty_override.push(idx);
                }
            }
        }
    }

    pub fn has_nacked_dirty(&self) -> bool {
        !self.dirty_override.is_empty()
    }
}

// --- ark-package reflection helpers ---

fn export_name(pkg: &Package, export_1based: PackageIndex) -> Result<String, String> {
    let idx = usize::try_from(export_1based - 1).map_err(|_| format!("invalid export index {export_1based}"))?;
    let exp = pkg.exports.get(idx).ok_or_else(|| format!("export {export_1based} out of range"))?;
    Ok(pkg.name(exp.object_name))
}

fn decode_export_field(pkg: &Package, raw_pkg_bytes: &[u8], export_1based: PackageIndex) -> Result<Field, String> {
    let idx = usize::try_from(export_1based - 1).map_err(|_| format!("invalid export index {export_1based}"))?;
    let exp = pkg.exports.get(idx).ok_or_else(|| format!("export {export_1based} out of range"))?;
    let class_name = pkg.class_of(exp);
    let (_, layout) = fields::LAYOUTS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(&class_name))
        .ok_or_else(|| format!("export {export_1based} has non-field class {class_name}"))?;

    let start = usize::try_from(exp.serial_offset).map_err(|_| "negative serial_offset")?;
    let size = usize::try_from(exp.serial_size).map_err(|_| "negative serial_size")?;
    let end = start.checked_add(size).filter(|&e| e <= raw_pkg_bytes.len()).ok_or("export bytes out of range")?;
    let slice = &raw_pkg_bytes[start..end];

    // Strip UObject tagged properties + optional GUID prefix via ark-package::props::Body::read
    // when present, falling back to bare field data for synthetic field-only exports.
    if let Ok(body) = ark_package::props::Body::read(pkg, exp, slice) {
        if let Ok(f) = fields::read_field(body.native, *layout) {
            return Ok(f);
        }
    }
    fields::read_field(slice, *layout)
}

fn collect_class_rep_specs(
    pkg: &Package,
    raw_pkg_bytes: &[u8],
    class_export_1based: PackageIndex,
) -> Result<Vec<RepFieldSpec>, String> {
    let field = decode_export_field(pkg, raw_pkg_bytes, class_export_1based)?;
    let Field::Class(cls) = field else {
        return Err(format!("export {class_export_1based} is not a UClass"));
    };
    let mut specs = Vec::new();
    // Inherit parent properties first if super_struct is an export inside this package.
    if cls.st.super_struct > 0 {
        specs.extend(collect_class_rep_specs(pkg, raw_pkg_bytes, cls.st.super_struct)?);
    }
    specs.extend(collect_chain_properties(pkg, raw_pkg_bytes, cls.st.children, |flags| {
        (flags & cpf::NET) != 0 && (flags & cpf::REP_SKIP) == 0
    })?);
    Ok(specs)
}

fn collect_chain_properties(
    pkg: &Package,
    raw_pkg_bytes: &[u8],
    mut cur: PackageIndex,
    predicate: impl Fn(u64) -> bool,
) -> Result<Vec<RepFieldSpec>, String> {
    let mut out = Vec::new();
    let mut visited = 0usize;
    while cur > 0 {
        visited += 1;
        if visited > pkg.exports.len() {
            return Err("cycle in UField::Next chain".into());
        }
        let field = decode_export_field(pkg, raw_pkg_bytes, cur)?;
        let next = match &field {
            Field::Property { next, array_dim, flags, rep_notify, extra } => {
                if predicate(*flags) {
                    let idx = (cur - 1) as usize;
                    let exp = &pkg.exports[idx];
                    let prop_class = pkg.class_of(exp);
                    let prop_name = pkg.name(exp.object_name);
                    let ty = resolve_property_type(pkg, raw_pkg_bytes, &prop_class, *extra)?;
                    let notify_name = pkg.name(*rep_notify);
                    let rep_notify = if (*flags & cpf::REP_NOTIFY) != 0 && !notify_name.eq_ignore_ascii_case("None") {
                        Some(notify_name)
                    } else {
                        None
                    };
                    out.push(RepFieldSpec {
                        name: prop_name,
                        ty,
                        condition: LifetimeCondition::None,
                        rep_notify,
                        array_dim: (*array_dim).max(1) as usize,
                    });
                }
                *next
            }
            Field::Function { st, .. } | Field::ScriptStruct { st, .. } => st.next,
            Field::Class(c) => c.st.next,
            Field::Enum { next, .. } => *next,
        };
        cur = next;
    }
    Ok(out)
}

fn resolve_object_name(pkg: &Package, idx: PackageIndex) -> String {
    if idx < 0 {
        pkg.imports
            .get((-idx - 1) as usize)
            .map(|i| pkg.name(i.object_name))
            .unwrap_or_default()
    } else if idx > 0 {
        pkg.exports
            .get((idx - 1) as usize)
            .map(|e| pkg.name(e.object_name))
            .unwrap_or_default()
    } else {
        String::new()
    }
}

fn resolve_property_type(
    pkg: &Package,
    raw_pkg_bytes: &[u8],
    prop_class: &str,
    extra: PropertyExtra,
) -> Result<RepPropertyType, String> {
    Ok(match prop_class {
        "BoolProperty" => RepPropertyType::Bool,
        "ByteProperty" => RepPropertyType::Byte,
        "Int8Property" => RepPropertyType::Int8,
        "Int16Property" => RepPropertyType::Int16,
        "IntProperty" => RepPropertyType::Int32,
        "Int64Property" => RepPropertyType::Int64,
        "UInt16Property" => RepPropertyType::UInt16,
        "UInt32Property" => RepPropertyType::UInt32,
        "UInt64Property" => RepPropertyType::UInt64,
        "FloatProperty" => RepPropertyType::Float,
        "DoubleProperty" => RepPropertyType::Double,
        "NameProperty" => RepPropertyType::Name,
        "StrProperty" | "TextProperty" => RepPropertyType::Str,
        "ObjectProperty" | "ClassProperty" | "WeakObjectProperty" | "LazyObjectProperty" | "InterfaceProperty" => {
            RepPropertyType::Object
        }
        "ArrayProperty" => {
            let PropertyExtra::Object(inner_idx) = extra else {
                return Err("ArrayProperty missing inner property ref".into());
            };
            if inner_idx > 0 {
                let inner_exp = &pkg.exports[(inner_idx - 1) as usize];
                let inner_cls = pkg.class_of(inner_exp);
                let inner_field = decode_export_field(pkg, raw_pkg_bytes, inner_idx)?;
                let inner_extra = match inner_field {
                    Field::Property { extra, .. } => extra,
                    _ => PropertyExtra::None,
                };
                let elem_ty = resolve_property_type(pkg, raw_pkg_bytes, &inner_cls, inner_extra)?;
                RepPropertyType::DynamicArray(Box::new(elem_ty))
            } else {
                RepPropertyType::DynamicArray(Box::new(RepPropertyType::Byte))
            }
        }
        "StructProperty" => {
            let PropertyExtra::Object(struct_idx) = extra else {
                return Err("StructProperty missing UScriptStruct ref".into());
            };
            let sname = resolve_object_name(pkg, struct_idx);
            match sname.as_str() {
                "Vector" => RepPropertyType::Vector,
                "Vector_NetQuantize" => RepPropertyType::VectorQuantize,
                "Vector_NetQuantize10" => RepPropertyType::VectorQuantize10,
                "Vector_NetQuantize100" => RepPropertyType::VectorQuantize100,
                "Rotator" => RepPropertyType::Rotator,
                "Rotator_NetQuantize" => RepPropertyType::RotatorQuantize,
                "RepMovement" => RepPropertyType::RepMovement,
                _ if struct_idx > 0 => {
                    let sfield = decode_export_field(pkg, raw_pkg_bytes, struct_idx)?;
                    if let Field::ScriptStruct { st, .. } = sfield {
                        let fields = collect_chain_properties(pkg, raw_pkg_bytes, st.children, |_| true)?;
                        RepPropertyType::Struct(fields)
                    } else {
                        RepPropertyType::Struct(Vec::new())
                    }
                }
                _ => RepPropertyType::Struct(Vec::new()),
            }
        }
        other => return Err(format!("unsupported replicated property class {other}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_package::fields::{Class, StructPart, write_field};
    use ark_package::script::Script;
    use ark_package::summary::{PACKAGE_FILE_TAG, Summary};
    use ark_package::{Export, Import, Region};
    use ue_archive::{ArkStr, NameRef, Writer};

    fn empty_script() -> Script {
        Script { byte_size: 0, tokens: Vec::new() }
    }

    /// Builds a real cooked `ark_package::Package` containing a `BlueprintGeneratedClass` with
    /// replicated properties (`Health`, `InventoryIds`, `bIsTamed`, non-replicated `LocalOnly`)
    /// and a `Function` (`ServerEatBerry(ItemId: Int32, bForce: Bool)`), then derives `RepLayout`
    /// straight from `ark_package` reflection!
    fn build_synthetic_ark_package() -> (Package, Vec<u8>) {
        let names = vec![
            "None",
            "/Script/CoreUObject",
            "Class",
            "BlueprintGeneratedClass",
            "FloatProperty",
            "BoolProperty",
            "ArrayProperty",
            "IntProperty",
            "Function",
            "Dodo_BP_C",
            "Health",
            "OnRep_Health",
            "bIsTamed",
            "InventoryIds",
            "InventoryIds_Inner",
            "LocalCache",
            "ServerEatBerry",
            "ItemId",
            "bForce",
            "ReturnValue",
        ]
        .into_iter()
        .map(ArkStr::new)
        .collect::<Vec<_>>();
        let n = |idx: i32| NameRef { index: idx, instance: 0 };

        // Imports (-1..-7): core reflection classes
        let imports = vec![
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(3) }, // -1 BlueprintGeneratedClass
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(4) }, // -2 FloatProperty
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(5) }, // -3 BoolProperty
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(6) }, // -4 ArrayProperty
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(7) }, // -5 IntProperty
            Import { class_package: n(1), class_name: n(2), outer: 0, object_name: n(8) }, // -6 Function
        ];

        // Serialize each export's field payload.
        let encode = |f: &Field| {
            let mut w = Writer::default();
            write_field(&mut w, f);
            w.into_vec()
        };

        // Export 1: Class Dodo_BP_C (children -> 2)
        let e1 = encode(&Field::Class(Box::new(Class {
            st: StructPart { next: 0, super_struct: 0, children: 2, script: empty_script() },
            func_map: vec![(n(16), 7)],
            flags: 0,
            within: 0,
            config_name: n(0),
            generated_by: 0,
            interfaces: Vec::new(),
            unused: 0,
            unused_name: n(0),
            cooked: 1,
            default_object: 0,
        })));
        // Export 2: Health (FloatProperty, CPF_Net | CPF_RepNotify, next -> 3)
        let e2 = encode(&Field::Property {
            next: 3,
            array_dim: 1,
            flags: cpf::NET | cpf::REP_NOTIFY,
            rep_notify: n(11),
            extra: PropertyExtra::None,
        });
        // Export 3: bIsTamed (BoolProperty, CPF_Net, next -> 4)
        let e3 = encode(&Field::Property {
            next: 4,
            array_dim: 1,
            flags: cpf::NET,
            rep_notify: n(0),
            extra: PropertyExtra::Bool { size: 1, native: 1 },
        });
        // Export 4: InventoryIds (ArrayProperty, CPF_Net, inner -> 5, next -> 6)
        let e4 = encode(&Field::Property {
            next: 6,
            array_dim: 1,
            flags: cpf::NET,
            rep_notify: n(0),
            extra: PropertyExtra::Object(5),
        });
        // Export 5: InventoryIds_Inner (IntProperty)
        let e5 = encode(&Field::Property {
            next: 0,
            array_dim: 1,
            flags: 0,
            rep_notify: n(0),
            extra: PropertyExtra::None,
        });
        // Export 6: LocalCache (IntProperty, NOT replicated -> must be excluded!)
        let e6 = encode(&Field::Property {
            next: 0,
            array_dim: 1,
            flags: 0,
            rep_notify: n(0),
            extra: PropertyExtra::None,
        });
        // Export 7: Function ServerEatBerry (children -> 8)
        let e7 = encode(&Field::Function {
            st: StructPart { next: 0, super_struct: 0, children: 8, script: empty_script() },
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            rep_offset: Some(0),
        });
        // Export 8: ItemId (IntProperty, CPF_Parm, next -> 9)
        let e8 = encode(&Field::Property {
            next: 9,
            array_dim: 1,
            flags: cpf::PARM,
            rep_notify: n(0),
            extra: PropertyExtra::None,
        });
        // Export 9: bForce (BoolProperty, CPF_Parm, next -> 10)
        let e9 = encode(&Field::Property {
            next: 10,
            array_dim: 1,
            flags: cpf::PARM,
            rep_notify: n(0),
            extra: PropertyExtra::Bool { size: 1, native: 1 },
        });
        // Export 10: ReturnValue (IntProperty, CPF_Parm | CPF_ReturnParm -> must be excluded!)
        let e10 = encode(&Field::Property {
            next: 0,
            array_dim: 1,
            flags: cpf::PARM | cpf::RETURN_PARM,
            rep_notify: n(0),
            extra: PropertyExtra::None,
        });

        let blobs = [e1, e2, e3, e4, e5, e6, e7, e8, e9, e10];
        let meta = [
            (-1, n(9)),
            (-2, n(10)),
            (-3, n(12)),
            (-4, n(13)),
            (-5, n(14)),
            (-5, n(15)),
            (-6, n(16)),
            (-5, n(17)),
            (-3, n(18)),
            (-5, n(19)),
        ];

        let mut raw = Vec::new();
        let mut exports = Vec::new();
        for ((class, object_name), blob) in meta.into_iter().zip(blobs.iter()) {
            let offset = raw.len() as i64;
            raw.extend_from_slice(blob);
            exports.push(Export {
                class,
                super_index: 0,
                outer: 0,
                object_name,
                object_flags: 0,
                serial_size: blob.len() as i64,
                serial_offset: offset,
                forced_export: 0,
                not_for_client: 0,
                not_for_server: 0,
                package_guid: [0; 16],
                package_flags: 0,
                not_for_editor_game: 0,
            });
        }
        raw.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());

        let summary = Summary {
            legacy_file_version: -3,
            legacy_ue3_version: 864,
            file_version_ue4: 405,
            file_version_licensee_ue4: 10,
            custom_versions: Vec::new(),
            total_header_size: 0,
            folder_name: ArkStr::new("None"),
            package_flags: 0,
            name_count: names.len() as i32,
            name_offset: 0,
            export_count: exports.len() as i32,
            export_offset: 0,
            import_count: imports.len() as i32,
            import_offset: 0,
            depends_offset: 0,
            string_asset_refs: None,
            thumbnail_table_offset: 0,
            guid: [0; 16],
            generations: Vec::new(),
            saved_by_engine_version: [0; 3],
            saved_by_engine_changelist: 0,
            saved_by_engine_branch: ArkStr::Empty,
            package_source: 0,
            additional_packages_to_cook: Vec::new(),
            asset_registry_data_offset: None,
            bulk_data_start_offset: raw.len() as i64 - 4,
            world_tile_info_data_offset: None,
            compression_flags: 0,
            compressed_chunks: Vec::new(),
        };

        let pkg = Package {
            summary,
            names,
            imports,
            exports,
            depends: Vec::new(),
            string_asset_refs: Vec::new(),
            asset_registry: Vec::new(),
            world_tile: None,
            regions: vec![(0, 0, Region::Summary)],
        };
        (pkg, raw)
    }

    #[test]
    fn rep_layout_builds_from_ark_package_and_replicates_deltas_arrays_and_rpcs() {
        let (pkg, raw) = build_synthetic_ark_package();
        let layout = RepLayout::from_package_class(&pkg, &raw, 1).unwrap();
        assert_eq!(layout.owner_name, "Dodo_BP_C");
        // Only Health, bIsTamed, InventoryIds are CPF_Net (LocalCache excluded).
        assert_eq!(layout.cmds.len(), 3);
        assert_eq!(layout.cmds[0].name, "Health");
        assert_eq!(layout.cmds[0].rep_notify.as_deref(), Some("OnRep_Health"));
        assert_eq!(layout.cmds[1].name, "bIsTamed");
        assert_eq!(layout.cmds[2].name, "InventoryIds");

        let mut srv_cache = NetGuidCache::new();
        let mut srv_map = PackageMap::new();
        let mut cli_cache = NetGuidCache::new();
        let mut cli_map = PackageMap::new();

        let mut srv_state = layout.default_state();
        let mut cli_state = layout.default_state();
        let mut shadow = layout.new_shadow_state();
        let flags = ReplicationFlags { is_initial: true, is_net_owner: true, ..Default::default() };

        // Tick 1: set Health=120.5, bIsTamed=true, InventoryIds=[10, 20, 30].
        srv_state[0] = RepValue::Float(120.5);
        srv_state[1] = RepValue::Bool(true);
        srv_state[2] = RepValue::Array(vec![RepValue::Int32(10), RepValue::Int32(20), RepValue::Int32(30)]);

        let mut w1 = BitWriter::new();
        let changed = layout
            .send_properties(&srv_state, &mut shadow, &flags, &mut w1, &mut srv_map, &srv_cache, true)
            .unwrap();
        assert_eq!(changed, vec![0, 1, 2]);
        let bits1 = w1.num_bits();
        let bytes1 = w1.into_bytes();
        let mut r1 = BitReader::new(&bytes1, bits1).unwrap();
        let notifies = layout.receive_properties(&mut cli_state, &mut r1, &mut cli_map, &mut cli_cache).unwrap();
        assert!(r1.at_end());
        assert_eq!(notifies, vec!["OnRep_Health"]);
        assert_eq!(cli_state, srv_state);

        // Tick 2: no changes -> 0 bits written!
        let mut w_noop = BitWriter::new();
        let changed_noop = layout
            .send_properties(&srv_state, &mut shadow, &flags, &mut w_noop, &mut srv_map, &srv_cache, false)
            .unwrap();
        assert!(changed_noop.is_empty());
        assert_eq!(w_noop.num_bits(), 0);

        // Tick 3: mutate ONLY element 1 of InventoryIds -> only element 1 sent in delta!
        srv_state[2] = RepValue::Array(vec![RepValue::Int32(10), RepValue::Int32(99), RepValue::Int32(30)]);
        let mut w3 = BitWriter::new();
        let changed3 = layout
            .send_properties(&srv_state, &mut shadow, &flags, &mut w3, &mut srv_map, &srv_cache, false)
            .unwrap();
        assert_eq!(changed3, vec![2]);
        shadow.track_packet(5, changed3);

        // Simulate packet 5 lost (NACKed) -> shadow marks cmd 2 dirty again for retransmit!
        shadow.on_packet_nacked(5);
        assert!(shadow.has_nacked_dirty());
        let mut w3_retry = BitWriter::new();
        let changed_retry = layout
            .send_properties(&srv_state, &mut shadow, &flags, &mut w3_retry, &mut srv_map, &srv_cache, false)
            .unwrap();
        assert_eq!(changed_retry, vec![2]);
        let bits3 = w3_retry.num_bits();
        let bytes3 = w3_retry.into_bytes();
        let mut r3 = BitReader::new(&bytes3, bits3).unwrap();
        let notifies3 = layout.receive_properties(&mut cli_state, &mut r3, &mut cli_map, &mut cli_cache).unwrap();
        assert!(notifies3.is_empty());
        assert_eq!(cli_state, srv_state);

        // RPC function layout derived directly from ark_package Export 7 (ServerEatBerry).
        let rpc_layout = RepLayout::from_package_function(&pkg, &raw, 7).unwrap();
        assert_eq!(rpc_layout.cmds.len(), 2); // ItemId + bForce; ReturnValue excluded!
        let rpc_args = vec![RepValue::Int32(0), RepValue::Bool(true)]; // ItemId=0 (default -> omitted!), bForce=true
        let mut wrpc = BitWriter::new();
        rpc_layout.send_rpc_params(&rpc_args, &mut wrpc, &mut srv_map, &srv_cache).unwrap();
        // ItemId default takes 1 bit (0), bForce takes 1 bit (1) -> only 2 bits total!
        assert_eq!(wrpc.num_bits(), 2);
        let rbits = wrpc.num_bits();
        let rbytes = wrpc.into_bytes();
        let mut rrpc = BitReader::new(&rbytes, rbits).unwrap();
        let decoded_args = rpc_layout.receive_rpc_params(&mut rrpc, &mut cli_map, &mut cli_cache).unwrap();
        assert_eq!(decoded_args, rpc_args);
        assert!(rrpc.at_end());
        // Keep srv_cache mutable borrow quiet:
        let _ = &mut srv_cache;
    }

    #[test]
    fn lifetime_conditions_filter_owner_initial_and_simulated_properties() {
        let layout = RepLayout::new(
            "PlayerState",
            vec![
                RepFieldSpec::simple("InitSeed", RepPropertyType::Int32).with_condition(LifetimeCondition::InitialOnly),
                RepFieldSpec::simple("PrivateStamina", RepPropertyType::Float).with_condition(LifetimeCondition::OwnerOnly),
                RepFieldSpec::simple("SimMeshState", RepPropertyType::Byte).with_condition(LifetimeCondition::SkipOwner),
            ],
        );
        let state = vec![RepValue::Int32(7), RepValue::Float(88.0), RepValue::Byte(2)];
        let cache = NetGuidCache::new();
        let mut pmap = PackageMap::new();

        // Owner on non-initial tick: ONLY PrivateStamina replicates.
        let mut sh = layout.new_shadow_state();
        let mut w = BitWriter::new();
        let owner_flags = ReplicationFlags { is_initial: false, is_net_owner: true, ..Default::default() };
        let ch = layout.send_properties(&state, &mut sh, &owner_flags, &mut w, &mut pmap, &cache, false).unwrap();
        assert_eq!(ch, vec![1]);

        // Non-owner on initial tick: InitSeed and SimMeshState replicate (PrivateStamina skipped).
        let mut sh2 = layout.new_shadow_state();
        let mut w2 = BitWriter::new();
        let sim_flags = ReplicationFlags { is_initial: true, is_net_owner: false, is_simulated_proxy: true, ..Default::default() };
        let ch2 = layout.send_properties(&state, &mut sh2, &sim_flags, &mut w2, &mut pmap, &cache, false).unwrap();
        assert_eq!(ch2, vec![0, 2]);
    }
}
