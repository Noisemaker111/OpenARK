//! Step 3a: Blueprint bytecode as ASE's `UStruct::SerializeExpr` (server 0x1f811e0) reads it.
//!
//! `UStruct::Serialize` (0x1f80b10) writes the in-memory bytecode size, the on-disk size, then the
//! tokens; loading reads tokens until the in-memory count reaches its size and stops the server if
//! it lands anywhere else ("Script serialization mismatch"). Each token is one byte and its
//! operands follow by the token's case in the function's jump table (tokens 0..=0x65; the tables
//! were read from ShooterGameServer.exe at 0x1f82270 / 0x1f821e0). Operands differ in size on disk
//! and in memory: an object reference is a 4-byte package index on disk and a pointer (8) in
//! memory, a name 8 bytes on disk and 12 in memory; everything else is the same size in both.
//! Tokens the table sends to the default case carry no operands (in this build that includes
//! `EX_DefaultVariable` 0x02 and `EX_ClassContext` 0x12). `EX_Breakpoint` (0x50) loads as
//! `EX_Tracepoint` (0x5E). ARK adds two tokens: 0x64 with one 8-byte value, and 0x65 with two
//! expressions (the `EX_Let` case).
//!
//! The truth check: a script's tokens use exactly the stored on-disk size and add up to exactly the
//! stored in-memory size, and written back they are the identical bytes.
use crate::PackageIndex;
use ue_archive::{NameRef, Reader, Writer};

/// One operand of a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    U8,
    U16,
    U32,
    U64,
    /// An object reference: 4 bytes on disk, 8 in memory.
    Obj,
    /// A name: 8 bytes on disk, 12 in memory.
    Name,
    /// A narrow string through its NUL.
    CStr,
    /// A UTF-16 string through its NUL.
    WStr,
    /// N 4-byte values (vector and rotator 3, transform 10).
    Words(usize),
    Expr,
    /// Expressions through the first one with this token (it is read too).
    Until(u8),
}

use Operand::*;

/// The operands of `token`, per its case in `SerializeExpr`'s jump table.
pub fn operands(token: u8) -> &'static [Operand] {
    match token {
        0x00 | 0x01 | 0x48 => &[Obj],                                  // local, instance, local-out variable: the property
        0x04 | 0x4e | 0x4f | 0x51 | 0x5d => &[Expr],                   // return, computed jump, pop flow if not, interface context, clear multicast
        0x06 | 0x4c | 0x5b => &[U32],                                  // jump, push execution flow, skip offset constant
        0x07 | 0x18 => &[U32, Expr],                                   // jump if not, skip
        0x09 => &[U16, U8, Expr],                                      // assert: line, debug mode, condition
        0x0f | 0x14 | 0x43 | 0x44 | 0x5c | 0x5f | 0x60 | 0x62 | 0x65 => &[Expr, Expr], // let family, add/remove multicast, ARK 0x65
        0x13 | 0x2e | 0x42 | 0x52 | 0x54 => &[Obj, Expr],              // meta cast, dynamic cast, struct member, interface casts
        0x19 | 0x1a => &[Expr, U32, Obj, U8, Expr],                    // context: object, skip, r-value property, type, call
        0x1b => &[Name, Until(0x16)],                                  // virtual function
        0x1c | 0x63 => &[Obj, Until(0x16)],                            // final function, call multicast delegate
        0x1d | 0x1e => &[U32],                                         // int, float constant
        0x1f => &[CStr],
        0x20 => &[Obj],                                                // object constant
        0x21 | 0x4b => &[Name],                                        // name constant, instance delegate
        0x22 | 0x23 => &[Words(3)],                                    // rotation, vector constant
        0x24 | 0x2c => &[U8],                                          // byte constant, int constant byte
        0x29 => &[Expr, Expr, Expr],                                   // text constant: source, key, namespace
        0x2b => &[Words(10)],                                          // transform constant
        0x2f => &[Obj, U32, Until(0x30)],                              // struct constant: struct, size, members
        0x31 => &[Expr, Until(0x32)],                                  // set array: target, elements
        0x34 => &[WStr],
        0x38 => &[U8, Expr],                                           // primitive cast
        0x61 => &[Name, Expr, Expr],                                   // bind delegate
        0x64 => &[U64],
        _ => &[],
    }
}

/// UE 4.5's names for the tokens (ARK's two additions named by number).
pub fn token_name(token: u8) -> &'static str {
    const NAMES: &[(u8, &str)] = &[
        (0x00, "LocalVariable"), (0x01, "InstanceVariable"), (0x02, "DefaultVariable"), (0x04, "Return"), (0x06, "Jump"),
        (0x07, "JumpIfNot"), (0x09, "Assert"), (0x0b, "Nothing"), (0x0f, "Let"), (0x12, "ClassContext"), (0x13, "MetaCast"),
        (0x14, "LetBool"), (0x15, "EndParmValue"), (0x16, "EndFunctionParms"), (0x17, "Self"), (0x18, "Skip"), (0x19, "Context"),
        (0x1a, "Context_FailSilent"), (0x1b, "VirtualFunction"), (0x1c, "FinalFunction"), (0x1d, "IntConst"), (0x1e, "FloatConst"),
        (0x1f, "StringConst"), (0x20, "ObjectConst"), (0x21, "NameConst"), (0x22, "RotationConst"), (0x23, "VectorConst"),
        (0x24, "ByteConst"), (0x25, "IntZero"), (0x26, "IntOne"), (0x27, "True"), (0x28, "False"), (0x29, "TextConst"),
        (0x2a, "NoObject"), (0x2b, "TransformConst"), (0x2c, "IntConstByte"), (0x2d, "NoInterface"), (0x2e, "DynamicCast"),
        (0x2f, "StructConst"), (0x30, "EndStructConst"), (0x31, "SetArray"), (0x32, "EndArray"), (0x34, "UnicodeStringConst"),
        (0x38, "PrimitiveCast"), (0x42, "StructMemberContext"), (0x43, "LetMulticastDelegate"), (0x44, "LetDelegate"),
        (0x48, "LocalOutVariable"), (0x4a, "DeprecatedOp4A"), (0x4b, "InstanceDelegate"), (0x4c, "PushExecutionFlow"),
        (0x4d, "PopExecutionFlow"), (0x4e, "ComputedJump"), (0x4f, "PopExecutionFlowIfNot"), (0x50, "Breakpoint"),
        (0x51, "InterfaceContext"), (0x52, "ObjToInterfaceCast"), (0x53, "EndOfScript"), (0x54, "CrossInterfaceCast"),
        (0x5a, "WireTracepoint"), (0x5b, "SkipOffsetConst"), (0x5c, "AddMulticastDelegate"), (0x5d, "ClearMulticastDelegate"),
        (0x5e, "Tracepoint"), (0x5f, "LetObj"), (0x60, "LetWeakObjPtr"), (0x61, "BindDelegate"), (0x62, "RemoveMulticastDelegate"),
        (0x63, "CallMulticastDelegate"), (0x64, "Ark64"), (0x65, "Ark65"),
    ];
    NAMES.iter().find(|(t, _)| *t == token).map_or("Unknown", |(_, n)| n)
}

/// One token and its operands.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub token: u8,
    pub args: Vec<Arg>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Obj(PackageIndex),
    Name(NameRef),
    /// Bytes through the NUL.
    CStr(Vec<u8>),
    /// Units through the NUL.
    WStr(Vec<u16>),
    Words(Vec<u32>),
    Expr(Expr),
    Exprs(Vec<Expr>),
}

/// A struct's script: its in-memory size as stored and its top-level expressions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    pub memory_size: i32,
    pub exprs: Vec<Expr>,
}

/// Nesting no cooked script reaches; deeper input is refused instead of overflowing the stack.
const MAX_DEPTH: usize = 512;

fn expr(r: &mut Reader, mem: &mut usize, depth: usize) -> Result<Expr, String> {
    if depth > MAX_DEPTH {
        return Err(format!("expressions nested deeper than {MAX_DEPTH}"));
    }
    let token = r.u8()?;
    *mem += 1;
    let mut args = Vec::with_capacity(operands(token).len());
    for op in operands(token) {
        args.push(match *op {
            U8 => {
                *mem += 1;
                Arg::U8(r.u8()?)
            }
            U16 => {
                *mem += 2;
                Arg::U16(r.u16()?)
            }
            U32 => {
                *mem += 4;
                Arg::U32(r.u32()?)
            }
            U64 => {
                *mem += 8;
                Arg::U64(r.u64()?)
            }
            Obj => {
                *mem += 8;
                Arg::Obj(r.i32()?)
            }
            Name => {
                *mem += 12;
                Arg::Name(r.name()?)
            }
            CStr => {
                let mut s = Vec::new();
                loop {
                    let c = r.u8()?;
                    s.push(c);
                    if c == 0 {
                        break;
                    }
                }
                *mem += s.len();
                Arg::CStr(s)
            }
            WStr => {
                let mut s = Vec::new();
                loop {
                    let c = r.u16()?;
                    s.push(c);
                    if c == 0 {
                        break;
                    }
                }
                *mem += 2 * s.len();
                Arg::WStr(s)
            }
            Words(n) => {
                *mem += 4 * n;
                Arg::Words((0..n).map(|_| r.u32()).collect::<Result<_, _>>()?)
            }
            Expr => Arg::Expr(expr(r, mem, depth + 1)?),
            Until(end) => {
                let mut list = Vec::new();
                loop {
                    let e = expr(r, mem, depth + 1)?;
                    let done = e.token == end;
                    list.push(e);
                    if done {
                        break;
                    }
                }
                Arg::Exprs(list)
            }
        });
    }
    Ok(Expr { token, args })
}

/// Reads `[in-memory size][on-disk size][tokens]` and checks both sizes.
pub fn read_script(r: &mut Reader) -> Result<Script, String> {
    let memory_size = r.i32()?;
    let disk_size = r.i32()?;
    let start = r.pos();
    let want = usize::try_from(memory_size).map_err(|_| format!("bytecode size {memory_size}"))?;
    let mut mem = 0usize;
    let mut exprs = Vec::new();
    while mem < want {
        let at = mem;
        exprs.push(expr(r, &mut mem, 0).map_err(|e| format!("bytecode expression {} at memory offset {at}: {e}", exprs.len()))?);
    }
    let used = r.pos() - start;
    if mem != want || i64::try_from(used).ok() != Some(i64::from(disk_size)) {
        return Err(format!("bytecode tokens add up to {mem} bytes in memory and {used} on disk; stored {memory_size} and {disk_size}"));
    }
    Ok(Script { memory_size, exprs })
}

fn write_expr(w: &mut Writer, e: &Expr) {
    w.u8(e.token);
    for a in &e.args {
        match a {
            Arg::U8(v) => w.u8(*v),
            Arg::U16(v) => w.u16(*v),
            Arg::U32(v) => w.u32(*v),
            Arg::U64(v) => w.u64(*v),
            Arg::Obj(v) => w.i32(*v),
            Arg::Name(n) => w.name(*n),
            Arg::CStr(s) => w.bytes(s),
            Arg::WStr(s) => s.iter().for_each(|&c| w.u16(c)),
            Arg::Words(v) => v.iter().for_each(|&x| w.u32(x)),
            Arg::Expr(e) => write_expr(w, e),
            Arg::Exprs(list) => list.iter().for_each(|e| write_expr(w, e)),
        }
    }
}

/// Writes the sizes and the tokens; the on-disk size is what the tokens take.
pub fn write_script(w: &mut Writer, s: &Script) {
    let mut body = Writer::default();
    s.exprs.iter().for_each(|e| write_expr(&mut body, e));
    w.i32(s.memory_size);
    w.count(body.len());
    w.bytes(body.as_slice());
}

/// Counts every token in `exprs` (nested ones too) into `counts[token]`.
pub fn count_tokens(exprs: &[Expr], counts: &mut [u64; 256]) {
    for e in exprs {
        counts[usize::from(e.token)] += 1;
        for a in &e.args {
            match a {
                Arg::Expr(x) => count_tokens(std::slice::from_ref(x), counts),
                Arg::Exprs(list) => count_tokens(list, counts),
                _ => {}
            }
        }
    }
}
