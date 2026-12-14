//! Content block payloads read through the server's rep layouts, each step from ShooterGameServer.pdb:
//! - Properties (`FRepLayout::ReceiveProperties` 0x2663a20): a `bDoChecksum` bit, the first handle
//!   (`SerializeIntPacked`; with checksums a `u32` after every handle), then the layout's commands in
//!   order (`ReceiveProperties_r` 0x2663910): each command visited is the next handle
//!   (`ReadProperty` 0x2662d70); the one the stream waits for reads its value and the next handle; 0
//!   ends the stream. A dynamic array (command type 0, `ReceiveProperties_DynamicArray_r` 0x2663490)
//!   is one handle: a `u16` count, its own handle stream from 0 over all elements' commands, then the
//!   outer stream's next handle.
//! - Fields after the properties (`FObjectReplicator::ReceivedBunch`, wrapped mode): until the
//!   payload ends, `SerializeInt(RepIndex, MaxIndex + 1)`, `SerializeIntPacked` payload bits and the
//!   payload. An RPC's payload (`ReceivePropertiesForRPC` 0x2666670) is per parameter a "has value"
//!   bit (none for a bool) and its commands (`SerializeProperties_r` 0x2666460); an array there is a
//!   `u16` count and the elements (`SerializeProperties_DynamicArray_r` 0x26662d0). A property
//!   field is a custom delta struct (`NetDeltaSerialize`), kept as it is.
//! - Values (`NetSerializeItem`): bool 1 bit (`UBoolProperty` 0x1fb89a0); byte
//!   `CeilLogTwo(enum names - 1)` bits with an enum, else 8 (`UByteProperty` 0x1fb8c40); object
//!   references by NetGUID (`UObjectPropertyBase` 0x1fb6660 -> `UPackageMapClient::SerializeObject`);
//!   a struct through its native `NetSerialize` (`UStructProperty` 0x1fbd810: any other struct is a
//!   fatal error, so the layout flattened it); everything else through `SerializeItem`
//!   (`UProperty` 0x1fb21c0): numbers as their bytes, `FString`, `FName` as a hardcoded bit then
//!   `SerializeInt(index, 411)` or the string and an `i32` number (`UPackageMap::SerializeName` 0x1f876b0).
//!
//! A payload is read into a tape of the primitives as the wire has them, which writes it back; what
//! no reader knows (a struct with no reader yet, a class missing from the dump) stays raw from there.
use crate::actor::{read_ref, write_ref, ObjRef};
use crate::bits::{Bits, Error, Reader, Result, UeString, Writer};
use crate::layout::{enum_bits, Index};
use crate::structs;
use ark_contracts::net_layout::{Cmd, Layout};

/// One primitive as the wire has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prim {
    Bit(bool),
    /// `SerializeInt(value, max)`.
    Int(u32, u32),
    /// `SerializeBits`: up to 64 bits, first bit lowest.
    Bits(u64, u8),
    /// `Serialize`: raw bytes.
    Bytes(Vec<u8>),
    /// `SerializeIntPacked` and its encoded length.
    Packed(u32, u8),
    Str(UeString),
    Ref(ObjRef),
    /// Delimited bits no reader took (a field's custom delta payload, the rest after a stop).
    Raw(Bits),
}

/// Reads primitives and keeps them.
pub struct Tape<'a> {
    pub r: Reader<'a>,
    pub out: Vec<Prim>,
}

impl<'a> Tape<'a> {
    pub fn new(r: Reader<'a>) -> Self {
        Self { r, out: Vec::new() }
    }

    pub fn bit(&mut self) -> Result<bool> {
        let b = self.r.bit()?;
        self.out.push(Prim::Bit(b));
        Ok(b)
    }

    pub fn int(&mut self, max: u32) -> Result<u32> {
        let v = self.r.int(max)?;
        self.out.push(Prim::Int(v, max));
        Ok(v)
    }

    pub fn bits(&mut self, n: u8) -> Result<u64> {
        let mut v = 0u64;
        for i in 0..n {
            v |= u64::from(self.r.bit()?) << i;
        }
        self.out.push(Prim::Bits(v, n));
        Ok(v)
    }

    pub fn bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        let b = (0..n).map(|_| self.r.byte()).collect::<Result<Vec<u8>>>()?;
        self.out.push(Prim::Bytes(b.clone()));
        Ok(b)
    }

    pub fn u16(&mut self) -> Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn packed(&mut self) -> Result<u32> {
        let (v, n) = self.r.packed()?;
        self.out.push(Prim::Packed(v, n));
        Ok(v)
    }

    pub fn string(&mut self) -> Result<UeString> {
        let s = self.r.string()?;
        self.out.push(Prim::Str(s.clone()));
        Ok(s)
    }

    pub fn obj(&mut self) -> Result<ObjRef> {
        let o = read_ref(&mut self.r, false, 0)?;
        self.out.push(Prim::Ref(o.clone()));
        Ok(o)
    }

    /// `FName` over the net (`UPackageMap::SerializeName`).
    pub fn name(&mut self) -> Result<()> {
        if self.bit()? {
            self.int(0x19b)?;
        } else {
            self.string()?;
            self.bytes(4)?;
        }
        Ok(())
    }

    pub fn raw(&mut self, n: usize) -> Result<Bits> {
        let b = self.r.bits(n)?;
        self.out.push(Prim::Raw(b.clone()));
        Ok(b)
    }
}

pub fn write(w: &mut Writer, tape: &[Prim]) {
    for p in tape {
        match p {
            Prim::Bit(b) => w.bit(*b),
            Prim::Int(v, max) => w.int(*v, *max),
            Prim::Bits(v, n) => (0..*n).for_each(|i| w.bit(v >> i & 1 != 0)),
            Prim::Bytes(b) => w.bytes(b),
            Prim::Packed(v, n) => w.packed(*v, *n),
            Prim::Str(s) => w.string(s),
            Prim::Ref(o) => write_ref(w, o),
            Prim::Raw(b) => w.bits(b),
        }
    }
}

/// Bits a tape holds raw (not decoded).
pub fn raw_bits(tape: &[Prim]) -> usize {
    tape.iter().map(|p| if let Prim::Raw(b) = p { b.len } else { 0 }).sum()
}

/// What one content block payload decoded to.
#[derive(Clone, Debug, Default)]
pub struct Payload {
    pub tape: Vec<Prim>,
    /// Property values read through the class layout.
    pub properties: u32,
    /// RPC fields whose parameters decoded, and custom delta fields kept raw.
    pub rpcs: u32,
    pub delta_fields: u32,
    /// Why decoding stopped early (the rest of the payload is raw).
    pub stop: Option<String>,
}

fn stop<T>(why: String) -> Result<T> {
    Err(Error(why))
}

/// Reads a content block payload for an object of `class` (`None`: not known).
pub fn read_payload(ix: &Index, class: Option<&str>, has_rep_layout: bool, bits: &Bits) -> Payload {
    let mut t = Tape::new(Reader::of(bits));
    let mut p = Payload::default();
    let r = (|| -> Result<()> {
        let Some(class) = class else { return stop("the object's class is not known".into()) };
        if has_rep_layout {
            let Some(l) = ix.layouts.get(class) else { return stop(format!("no rep layout for {class}")) };
            p.properties += properties(&mut t, l)?;
        }
        while !t.r.at_end() {
            let Some(max) = ix.max_index(class) else { return stop(format!("no class net cache for {class}")) };
            let index = t.int(max as u32 + 1)?;
            if index as i32 > max {
                return stop(format!("field {index} past {class}'s {max}"));
            }
            let n = t.packed()? as usize;
            let Some((owner, f)) = ix.field(class, index as i32) else { return stop(format!("{class} has no field {index}")) };
            if !f.rpc {
                t.raw(n)?;
                p.delta_fields += 1;
                continue;
            }
            let path = format!("{owner}.{}", f.name);
            let Some(l) = ix.layouts.get(&path) else { return stop(format!("no rep layout for RPC {path}")) };
            let body = t.r.bits(n)?;
            let mut sub = Tape::new(Reader::of(&body));
            rpc(&mut sub, l).map_err(|e| Error(format!("{path}: {}", e.0)))?;
            if !sub.r.at_end() {
                return stop(format!("{path}: {} of {n} bits left", sub.r.left()));
            }
            t.out.extend(sub.out);
            p.rpcs += 1;
        }
        Ok(())
    })();
    if let Err(e) = r {
        p.stop = Some(e.0);
        let rest = t.r.rest();
        if rest.len > 0 {
            t.out.push(Prim::Raw(rest));
        }
    }
    p.tape = t.out;
    p
}

/// The property section; returns the values read.
fn properties(t: &mut Tape, l: &Layout) -> Result<u32> {
    if t.bit()? {
        return stop("property checksums are on".into());
    }
    let mut s = Handles { current: 0, waiting: t.packed()?, values: 0 };
    let end = l.cmds.len().saturating_sub(1);
    handles(t, l, 0, end, &mut s)?;
    if s.waiting != 0 {
        return stop(format!("handle {} past {}'s commands", s.waiting, l.owner));
    }
    Ok(s.values)
}

struct Handles {
    current: u32,
    waiting: u32,
    values: u32,
}

fn handles(t: &mut Tape, l: &Layout, start: usize, end: usize, s: &mut Handles) -> Result<()> {
    let mut i = start;
    while i < end {
        let c = &l.cmds[i];
        s.current += 1;
        if c.kind == 0 {
            if s.current == s.waiting {
                let n = t.u16()?;
                s.waiting = t.packed()?;
                let outer = std::mem::replace(&mut s.current, 0);
                for _ in 0..n {
                    handles(t, l, i + 1, usize::from(c.end_cmd).saturating_sub(1), s)?;
                }
                s.current = outer;
                s.waiting = t.packed()?;
            }
            i = usize::from(c.end_cmd);
            continue;
        }
        if s.current == s.waiting {
            value(t, c)?;
            s.values += 1;
            s.waiting = t.packed()?;
        }
        i += 1;
    }
    Ok(())
}

/// An RPC's parameters.
fn rpc(t: &mut Tape, l: &Layout) -> Result<()> {
    for p in &l.parents {
        let first = l.cmds.get(usize::from(p.cmd_start)).ok_or_else(|| Error(format!("parent {} has no command", p.property)))?;
        if first.property_class != "BoolProperty" && !t.bit()? {
            continue;
        }
        serialize(t, l, usize::from(p.cmd_start), usize::from(p.cmd_end))?;
    }
    Ok(())
}

fn serialize(t: &mut Tape, l: &Layout, start: usize, end: usize) -> Result<()> {
    let mut i = start;
    while i < end {
        let c = &l.cmds[i];
        if c.kind == 0 {
            let n = t.u16()?;
            for _ in 0..n {
                serialize(t, l, i + 1, usize::from(c.end_cmd).saturating_sub(1))?;
            }
            i = usize::from(c.end_cmd);
            continue;
        }
        value(t, c)?;
        i += 1;
    }
    Ok(())
}

/// One command's value (`NetSerializeItem`).
pub fn value(t: &mut Tape, c: &Cmd) -> Result<()> {
    match c.property_class.as_str() {
        "BoolProperty" => {
            t.bit()?;
        }
        "ByteProperty" => {
            let n = c.detail.parse::<u32>().map_or(8, enum_bits);
            t.bits(n)?;
        }
        "IntProperty" | "UInt32Property" | "FloatProperty" | "Int64Property" | "UInt64Property" | "DoubleProperty" | "Int16Property" | "UInt16Property" | "Int8Property" => {
            t.bytes(usize::from(c.element_size))?;
        }
        "NameProperty" => t.name()?,
        "StrProperty" => {
            t.string()?;
        }
        "ObjectProperty" | "ClassProperty" | "WeakObjectProperty" | "LazyObjectProperty" | "AssetObjectProperty" | "AssetClassProperty" | "InterfaceProperty" => {
            t.obj()?;
        }
        "StructProperty" => structs::read(t, &c.detail)?,
        other => return stop(format!("no reader for {other} values")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::net_layout::{Parent, ClassCache, Field};

    fn cmd(kind: u8, end_cmd: u16, class: &str, size: u16, detail: &str) -> Cmd {
        Cmd { kind, end_cmd, element_size: size, property_class: class.into(), detail: detail.into(), ..Cmd::default() }
    }

    fn index() -> Index {
        let mut ix = Index::default();
        // Actor: bHidden (bool), Health (float), an array of ints, then the end.
        ix.layouts.insert(
            "/Script/X.A".into(),
            Layout {
                owner: "/Script/X.A".into(),
                cmds: vec![cmd(3, 0, "BoolProperty", 1, "-"), cmd(4, 0, "FloatProperty", 4, "-"), cmd(0, 5, "ArrayProperty", 4, "-"), cmd(5, 0, "IntProperty", 4, "-"), cmd(1, 0, "-", 0, "-"), cmd(1, 0, "-", 0, "-")],
                ..Layout::default()
            },
        );
        ix.layouts.insert(
            "/Script/X.A.ServerSay".into(),
            Layout {
                owner: "/Script/X.A.ServerSay".into(),
                function: true,
                parents: vec![
                    Parent { property: "Loud".into(), cmd_start: 0, cmd_end: 1, ..Parent::default() },
                    Parent { property: "Kind".into(), cmd_start: 1, cmd_end: 2, ..Parent::default() },
                    Parent { property: "Text".into(), cmd_start: 2, cmd_end: 3, ..Parent::default() },
                ],
                cmds: vec![cmd(3, 0, "BoolProperty", 1, "-"), cmd(6, 0, "ByteProperty", 1, "5"), cmd(19, 0, "StrProperty", 16, "-"), cmd(1, 0, "-", 0, "-")],
            },
        );
        ix.classes.insert(
            "/Script/X.A".into(),
            ClassCache { class: "/Script/X.A".into(), fields_base: 0, field_count: 3, super_class: "-".into(), fields: vec![Field { index: 2, rpc: true, name: "ServerSay".into() }] },
        );
        ix
    }

    #[test]
    fn properties_arrays_and_rpcs_read_and_write_back() {
        let ix = index();
        let mut w = Writer::default();
        w.bit(false); // no checksums
        w.packed(2, 1); // handle 2: Health
        w.bytes(&1.5f32.to_le_bytes());
        w.packed(3, 1); // handle 3: the array
        w.u16(2);
        w.packed(2, 1); // element 1's int
        w.bytes(&7i32.to_le_bytes());
        w.packed(0, 1);
        w.packed(0, 1); // end of the properties
        w.int(2, 4); // field 2: ServerSay
        let mut body = Writer::default();
        body.bit(true); // Loud (no presence bit)
        body.bit(true); // Kind present
        body.bit(true); // 3 of 5 names -> CeilLogTwo(4) = 2 bits: 3
        body.bit(true);
        body.bit(false); // Text absent
        w.packed(body.bits.len as u32, 1);
        w.bits(&body.bits);
        let p = read_payload(&ix, Some("/Script/X.A"), true, &w.bits);
        assert_eq!(p.stop, None);
        assert_eq!((p.properties, p.rpcs), (2, 1));
        let mut back = Writer::default();
        write(&mut back, &p.tape);
        assert_eq!(back.bits, w.bits);
        assert_eq!(raw_bits(&p.tape), 0);
    }

    #[test]
    fn an_unknown_class_keeps_the_payload_raw() {
        let mut w = Writer::default();
        w.u32(0xdead_beef);
        let p = read_payload(&index(), None, true, &w.bits);
        assert!(p.stop.is_some());
        assert_eq!(raw_bits(&p.tape), 32);
        let mut back = Writer::default();
        write(&mut back, &p.tape);
        assert_eq!(back.bits, w.bits);
    }

    #[test]
    fn enum_bytes_use_ceil_log_two_of_the_names_less_one() {
        assert_eq!([0, 1, 2, 3, 4, 5, 9, 17, 256, 257].map(enum_bits), [0, 0, 0, 1, 2, 2, 3, 4, 8, 8]);
    }
}
