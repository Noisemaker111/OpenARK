//! Actor channel bunches, each format from the server binary (ShooterGameServer.pdb):
//! - NetGUID references (`UPackageMapClient::InternalLoadObject` 0x2615e20): a raw `u32` NetGUID
//!   (0 none, 1 "by path", odd static, even dynamic); inside an export block a flags byte for any
//!   NetGUID but 1 (bit 0: a path follows); with a path, the outer's reference, the path `FString`,
//!   and for a static object with no outer (a package) its 16-byte GUID.
//! - Export blocks (`ReceiveNetGUIDBunch` 0x2616ae0, read first in any raw bunch that has them,
//!   `UChannel::ReceivedRawBunch`): `i32` count (at most 0x800), ARK's `i32` generation, the entries.
//! - The must-be-mapped list (`UActorChannel::ReceivedBunch` 0x24fbf30, server to client only):
//!   `u16` count, then `u32` NetGUIDs.
//! - Spawn info on a channel's first bunch (`SerializeNewActor` 0x2615530): the actor's reference;
//!   for a dynamic actor its archetype's, then location and velocity as `PackedVector<10,24>` around a
//!   `FRotator::SerializeCompressedShort` rotation. `APlayerController::OnSerializeNewActor`
//!   (0x14262ac70) then appends one trailing `NetPlayerIndex` byte for `PlayerController` spawns
//!   (see [`SpawnInfo::net_player_index`]).
//! - Content blocks (`UActorChannel::ProcessBunch` 0x24fc1d0, `ReadContentBlockHeader` 0x24fde30) on
//!   a connection in ARK's wrapped mode (`[UNetConnection+0x144] == 1`): `bHasRepLayout`, `bIsActor`;
//!   for a subobject its reference and `bStablyNamed`, then one more bit when stably named, else its
//!   class's reference (NetGUID 0: the subobject was deleted and no payload follows); then
//!   `SerializeIntPacked` payload bits and the payload. Client-to-server headers omit
//!   `bStablyNamed` and the class reference entirely (the writer is not the server).
use crate::bits::{Bits, Error, Reader, Result, UeString, Writer, packed_len};

/// A reference to an object by NetGUID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObjRef {
    pub guid: u32,
    /// The export flags byte (export blocks only, never for NetGUID 1).
    pub flags: Option<u8>,
    pub path: Option<Box<PathRef>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRef {
    pub outer: ObjRef,
    pub name: UeString,
    pub package_guid: Option<[u8; 16]>,
}

impl ObjRef {
    pub fn dynamic(&self) -> bool {
        self.guid != 0 && self.guid & 1 == 0
    }

    /// The full path this reference names (outer first), if it carries one.
    pub fn full_path(&self) -> Option<String> {
        let p = self.path.as_ref()?;
        let name = p.name.text();
        Some(match p.outer.full_path() {
            Some(o) => format!("{o}.{name}"),
            None => name,
        })
    }
}

pub fn read_ref(r: &mut Reader, exporting: bool, depth: u32) -> Result<ObjRef> {
    if depth > 16 {
        return Err(Error("reference nested over 16 deep".into()));
    }
    let guid = r.u32()?;
    if guid == 0 {
        return Ok(ObjRef::default());
    }
    let flags = if guid != 1 && exporting { Some(r.byte()?) } else { None };
    let path = if guid == 1 || flags.is_some_and(|f| f & 1 != 0) {
        let outer = read_ref(r, exporting, depth + 1)?;
        let name = r.string()?;
        let package_guid = if guid & 1 != 0 && outer.guid == 0 { Some(r.bytes::<16>()?) } else { None };
        Some(Box::new(PathRef { outer, name, package_guid }))
    } else {
        None
    };
    Ok(ObjRef { guid, flags, path })
}

pub fn write_ref(w: &mut Writer, o: &ObjRef) {
    w.u32(o.guid);
    if o.guid == 0 {
        return;
    }
    if let Some(f) = o.flags {
        w.byte(f);
    }
    if let Some(p) = &o.path {
        write_ref(w, &p.outer);
        w.string(&p.name);
        if let Some(g) = &p.package_guid {
            w.bytes(g);
        }
    }
}

/// An export block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exports {
    pub generation: i32,
    pub entries: Vec<ObjRef>,
}

pub fn read_exports(r: &mut Reader) -> Result<Exports> {
    let n = r.i32()?;
    let generation = r.i32()?;
    if !(0..=0x800).contains(&n) {
        return Err(Error(format!("export block of {n} entries")));
    }
    let entries = (0..n).map(|_| read_ref(r, true, 0)).collect::<Result<Vec<_>>>()?;
    Ok(Exports { generation, entries })
}

pub fn write_exports(w: &mut Writer, e: &Exports) {
    w.i32(e.entries.len() as i32);
    w.i32(e.generation);
    e.entries.iter().for_each(|o| write_ref(w, o));
}

/// `ReadPackedVector<Scale, MaxBits>`: the bits per component (`SerializeInt(.., MaxBits)`), then
/// each component biased by `1 << (bits + 1)` in `SerializeInt(.., 1 << (bits + 2))`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedVector {
    pub bits: u32,
    pub d: [u32; 3],
}

pub fn read_packed_vector(r: &mut Reader, max_bits: u32) -> Result<PackedVector> {
    let bits = r.int(max_bits)?;
    // `1 << (bits + 2)` as the exe computes it: a 32-bit shift by the count mod 32.
    let max = 1u32.wrapping_shl(bits + 2);
    Ok(PackedVector { bits, d: [r.int(max)?, r.int(max)?, r.int(max)?] })
}

pub fn write_packed_vector(w: &mut Writer, v: &PackedVector, max_bits: u32) {
    w.int(v.bits, max_bits);
    v.d.iter().for_each(|&d| w.int(d, 1u32.wrapping_shl(v.bits + 2)));
}

/// `FRotator::SerializeCompressedShort`: per axis (pitch, yaw, roll) a bit, then the axis as `u16` when set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShortRotator(pub [Option<u16>; 3]);

pub fn read_short_rotator(r: &mut Reader) -> Result<ShortRotator> {
    let mut out = [None; 3];
    for a in &mut out {
        if r.bit()? {
            *a = Some(r.u16()?);
        }
    }
    Ok(ShortRotator(out))
}

pub fn write_short_rotator(w: &mut Writer, v: &ShortRotator) {
    for a in v.0 {
        w.bit(a.is_some());
        if let Some(x) = a {
            w.u16(x);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnInfo {
    pub archetype: ObjRef,
    pub location: PackedVector,
    pub rotation: ShortRotator,
    pub velocity: PackedVector,
    /// Trailing `APlayerController::NetPlayerIndex` byte (`OnSerializeNewActor`): `Some` only for
    /// `PlayerController` archetypes, so writing it back is byte-exact.
    pub net_player_index: Option<u8>,
}

/// Whether an archetype path (or class path) is a `PlayerController` (incl. `ShooterPlayerController`).
pub fn is_player_controller_path(path: &str) -> bool {
    path.contains("PlayerController")
}

/// A channel's first bunch from the server: which actor, and where to spawn a dynamic one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spawn {
    pub actor: ObjRef,
    pub info: Option<SpawnInfo>,
}

/// `player_controller`: the caller knows the archetype is a `PlayerController` (from an export
/// block or the layout dump, which this layer cannot see). A by-path archetype naming one is
/// also detected here.
pub fn read_spawn_dir(r: &mut Reader, player_controller: bool) -> Result<Spawn> {
    let actor = read_ref(r, false, 0)?;
    if !actor.dynamic() || r.at_end() {
        return Ok(Spawn { actor, info: None });
    }
    let archetype = read_ref(r, false, 0)?;
    let location = read_packed_vector(r, 24)?;
    let rotation = read_short_rotator(r)?;
    let velocity = read_packed_vector(r, 24)?;
    let player_controller = player_controller
        || archetype.full_path().is_some_and(|p| is_player_controller_path(&p));
    let net_player_index = if player_controller { Some(r.byte()?) } else { None };
    Ok(Spawn { actor, info: Some(SpawnInfo { archetype, location, rotation, velocity, net_player_index }) })
}

pub fn read_spawn(r: &mut Reader) -> Result<Spawn> {
    read_spawn_dir(r, false)
}

pub fn write_spawn(w: &mut Writer, s: &Spawn) {
    write_ref(w, &s.actor);
    if let Some(i) = &s.info {
        write_ref(w, &i.archetype);
        write_packed_vector(w, &i.location, 24);
        write_short_rotator(w, &i.rotation);
        write_packed_vector(w, &i.velocity, 24);
        if let Some(idx) = i.net_player_index {
            w.byte(idx);
        }
    }
}

/// Which object a content block replicates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Actor,
    /// A subobject named stably (found by path); `flag` is the bit that follows.
    Stable { obj: ObjRef, flag: bool },
    /// A subobject created by class; class NetGUID 0 deletes it (no payload).
    Dynamic { obj: ObjRef, class: ObjRef },
    /// A client-to-server subobject: the header carries only its reference (no `bStablyNamed`,
    /// no class reference), as `ReadContentBlockHeader` reads it on the server.
    ClientSubobject { obj: ObjRef },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub has_rep_layout: bool,
    pub target: Target,
    /// `None` for a deleted subobject. `packed` is the payload size's encoded length.
    pub payload: Option<(Bits, u8)>,
}

/// `from_server` false: a client-to-server header, which omits `bStablyNamed` and the
/// subobject class reference for subobjects.
pub fn read_block_dir(r: &mut Reader, from_server: bool) -> Result<Block> {
    let has_rep_layout = r.bit()?;
    let target = if r.bit()? {
        Target::Actor
    } else {
        let obj = read_ref(r, false, 0)?;
        if !from_server {
            Target::ClientSubobject { obj }
        } else if r.bit()? {
            Target::Stable { obj, flag: r.bit()? }
        } else {
            Target::Dynamic { obj, class: read_ref(r, false, 0)? }
        }
    };
    if matches!(&target, Target::Dynamic { class, .. } if class.guid == 0) {
        return Ok(Block { has_rep_layout, target, payload: None });
    }
    let (n, len) = r.packed()?;
    let bits = r.bits(n as usize)?;
    Ok(Block { has_rep_layout, target, payload: Some((bits, len)) })
}

pub fn read_block(r: &mut Reader) -> Result<Block> {
    read_block_dir(r, true)
}

pub fn write_block_dir(w: &mut Writer, b: &Block, from_server: bool) {
    w.bit(b.has_rep_layout);
    match &b.target {
        Target::Actor => w.bit(true),
        Target::Stable { obj, flag } => {
            w.bit(false);
            write_ref(w, obj);
            if from_server {
                w.bit(true);
                w.bit(*flag);
            }
        }
        Target::Dynamic { obj, class } => {
            w.bit(false);
            write_ref(w, obj);
            if from_server {
                w.bit(false);
                write_ref(w, class);
            }
        }
        Target::ClientSubobject { obj } => {
            w.bit(false);
            write_ref(w, obj);
            if from_server {
                // No client form exists server-to-client; write the stably-named form.
                w.bit(true);
                w.bit(false);
            }
        }
    }
    if let Some((bits, len)) = &b.payload {
        w.packed(bits.len as u32, *len);
        w.bits(bits);
    }
}

pub fn write_block(w: &mut Writer, b: &Block) {
    write_block_dir(w, b, true);
}

/// A whole (merged) actor channel bunch after its exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorBunch {
    pub must_be_mapped: Option<Vec<u32>>,
    pub spawn: Option<Spawn>,
    pub blocks: Vec<Block>,
    /// What did not decode, from where it stopped.
    pub rest: Bits,
    pub error: Option<String>,
    /// Direction the bunch was read in; subobject headers write back in it.
    pub from_server: bool,
}

impl Default for ActorBunch {
    fn default() -> Self {
        Self { must_be_mapped: None, spawn: None, blocks: Vec::new(), rest: Bits::default(), error: None, from_server: true }
    }
}

/// `spawn`: this is the channel's first bunch from the server. `from_server` selects the
/// subobject header form; `player_controller` says the spawn's archetype is one (see
/// [`read_spawn_dir`]).
pub fn read_actor_bunch_dir(bits: &Bits, must_be_mapped: bool, spawn: bool, from_server: bool, player_controller: bool) -> ActorBunch {
    let mut r = Reader::of(bits);
    let mut out = ActorBunch { from_server, ..ActorBunch::default() };
    let mut step = || -> Result<()> {
        if must_be_mapped {
            let n = r.u16()?;
            out.must_be_mapped = Some((0..n).map(|_| r.u32()).collect::<Result<Vec<u32>>>()?);
        }
        if spawn {
            out.spawn = Some(read_spawn_dir(&mut r, player_controller)?);
        }
        while !r.at_end() {
            let at = r.clone();
            match read_block_dir(&mut r, from_server) {
                Ok(b) => out.blocks.push(b),
                Err(e) => {
                    r = at;
                    return Err(e);
                }
            }
        }
        Ok(())
    };
    if let Err(e) = step() {
        out.error = Some(e.0);
    }
    out.rest = r.rest();
    out
}

/// Server-to-client reading (the historical form, kept for existing callers).
pub fn read_actor_bunch(bits: &Bits, must_be_mapped: bool, spawn: bool) -> ActorBunch {
    read_actor_bunch_dir(bits, must_be_mapped, spawn, true, false)
}

pub fn write_actor_bunch(a: &ActorBunch) -> Bits {
    let mut w = Writer::default();
    if let Some(list) = &a.must_be_mapped {
        w.u16(list.len() as u16);
        list.iter().for_each(|&g| w.u32(g));
    }
    if let Some(s) = &a.spawn {
        write_spawn(&mut w, s);
    }
    a.blocks.iter().for_each(|b| write_block_dir(&mut w, b, a.from_server));
    w.bits(&a.rest);
    w.bits
}

/// The shortest packed length, for building blocks.
pub fn packed_size_len(bits: &Bits) -> u8 {
    packed_len(bits.len as u32)
}
