//! Control channel messages (`FNetControlMessage<N>`, channel 0): a type byte, then the message's
//! fields in order. Field lists are the ones arkswarm checked against `UWorld::NotifyControlMessage`
//! and `UPendingNetGame::NotifyControlMessage` (ARK adds mod info, BattlEye, events and world
//! modifiers). A type not listed here stops the decode; the rest of the bunch stays raw.
use crate::bits::{Bits, Reader, Result, UeString, Writer};

/// One field's wire type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum F {
    U8,
    I32,
    U32,
    U64,
    Str,
    Guid,
    /// `FUniqueNetIdRepl`: `i32` size, then the id's string when the size is positive.
    NetId,
    /// `i32` length, then that many bytes.
    Blob,
}

/// (type, name, fields).
pub const MESSAGES: &[(u8, &str, &[F])] = &[
    (0, "Hello", &[F::U8, F::Str, F::I32, F::I32, F::Guid, F::U32]),
    (1, "Welcome", &[F::Str, F::Str]),
    (2, "Upgrade", &[F::I32, F::I32]),
    (3, "Challenge", &[F::I32, F::Str]),
    (4, "Netspeed", &[F::I32]),
    (5, "Login", &[F::Str, F::Str, F::NetId, F::U8]),
    (6, "Failure", &[F::Str]),
    (9, "Join", &[F::U64]),
    (18, "NetGUIDAssign", &[F::U32, F::Str]),
    (19, "BuildIdMismatch", &[F::U32]),
    (20, "ModInfoPrimary", &[F::Str, F::U64, F::Guid]),
    (21, "ModInfoExtra", &[F::Str, F::U64, F::Guid]),
    (22, "BattlEye", &[F::Str]),
    (23, "TinyToken", &[F::Blob]),
    (29, "ActiveEvent", &[F::Str]),
    (30, "WorldModifier", &[F::Str]),
];

/// One field's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum V {
    U8(u8),
    I32(i32),
    U32(u32),
    U64(u64),
    Str(UeString),
    Guid([u32; 4]),
    NetId(i32, Option<UeString>),
    Blob(i32, Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: u8,
    pub fields: Vec<V>,
}

impl Message {
    pub fn name(&self) -> &'static str {
        MESSAGES.iter().find(|m| m.0 == self.kind).map_or("?", |m| m.1)
    }
}

fn read_field(r: &mut Reader, f: F) -> Result<V> {
    Ok(match f {
        F::U8 => V::U8(r.byte()?),
        F::I32 => V::I32(r.i32()?),
        F::U32 => V::U32(r.u32()?),
        F::U64 => V::U64(r.u64()?),
        F::Str => V::Str(r.string()?),
        F::Guid => V::Guid([r.u32()?, r.u32()?, r.u32()?, r.u32()?]),
        F::NetId => {
            let size = r.i32()?;
            V::NetId(size, if size > 0 { Some(r.string()?) } else { None })
        }
        F::Blob => {
            let n = r.i32()?;
            if !(0..=4096).contains(&n) {
                return Err(crate::bits::Error(format!("blob of {n} bytes")));
            }
            V::Blob(n, (0..n).map(|_| r.byte()).collect::<Result<Vec<u8>>>()?)
        }
    })
}

fn write_field(w: &mut Writer, v: &V) {
    match v {
        V::U8(x) => w.byte(*x),
        V::I32(x) => w.i32(*x),
        V::U32(x) => w.u32(*x),
        V::U64(x) => w.u64(*x),
        V::Str(s) => w.string(s),
        V::Guid(g) => g.iter().for_each(|&x| w.u32(x)),
        V::NetId(size, s) => {
            w.i32(*size);
            if let Some(s) = s {
                w.string(s);
            }
        }
        V::Blob(n, b) => {
            w.i32(*n);
            w.bytes(b);
        }
    }
}

/// A control bunch: the messages it holds, and what follows an unknown type (or a message that
/// does not fit) as raw bits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control {
    pub messages: Vec<Message>,
    pub rest: Bits,
}

pub fn decode(bits: &Bits) -> Control {
    let mut r = Reader::of(bits);
    let mut out = Control::default();
    while r.left() >= 8 {
        let at = r.clone();
        let kind = match r.byte() {
            Ok(k) => k,
            Err(_) => break,
        };
        let Some((_, _, fields)) = MESSAGES.iter().find(|m| m.0 == kind) else {
            r = at;
            break;
        };
        match fields.iter().map(|&f| read_field(&mut r, f)).collect::<Result<Vec<V>>>() {
            Ok(fields) => out.messages.push(Message { kind, fields }),
            Err(_) => {
                r = at;
                break;
            }
        }
    }
    out.rest = r.rest();
    out
}

pub fn encode(c: &Control) -> Bits {
    let mut w = Writer::default();
    for m in &c.messages {
        w.byte(m.kind);
        m.fields.iter().for_each(|v| write_field(&mut w, v));
    }
    w.bits(&c.rest);
    w.bits
}
