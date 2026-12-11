//! Full decode of the SM4/SM5 token stream into instructions with typed operands.
//! Every instruction must consume exactly the tokens its length field claims; a shader
//! that doesn't is reported, never guessed at.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comps {
    None,
    One,
    Mask(u8),
    Swizzle([u8; 4]),
    Select(u8),
}

#[derive(Clone, Debug)]
pub enum Index {
    Imm(u32),
    Rel(Box<Operand>),
    ImmPlusRel(u32, Box<Operand>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Modifier {
    #[default]
    None,
    Neg,
    Abs,
    AbsNeg,
}

#[derive(Clone, Debug)]
pub struct Operand {
    pub ty: u32,
    pub comps: Comps,
    pub index: Vec<Index>,
    pub modifier: Modifier,
    /// Immediate values for immediate32/64 operands.
    pub imm: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Instr {
    pub op: u32,
    /// The opcode token's control bits (11..23): saturate, test-nonzero, resinfo type...
    pub control: u32,
    pub saturate: bool,
    /// Extended opcode tokens (sample offsets, resource dimension, return type).
    pub ext: Vec<u32>,
    pub operands: Vec<Operand>,
    /// Non-operand tokens that some declarations carry (counts, flags, strides).
    pub raw: Vec<u32>,
}

pub mod optype {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 2;
    pub const INDEXABLE_TEMP: u32 = 3;
    pub const IMM32: u32 = 4;
    pub const IMM64: u32 = 5;
    pub const SAMPLER: u32 = 6;
    pub const RESOURCE: u32 = 7;
    pub const CONSTANT_BUFFER: u32 = 8;
    pub const IMM_CONSTANT_BUFFER: u32 = 9;
    pub const INPUT_PRIMITIVEID: u32 = 11;
    pub const OUTPUT_DEPTH: u32 = 12;
    pub const NULL: u32 = 13;
    pub const OUTPUT_COVERAGE_MASK: u32 = 15;
    pub const UAV: u32 = 30;
    pub const TGSM: u32 = 31;
    pub const THREAD_ID: u32 = 32;
    pub const THREAD_GROUP_ID: u32 = 33;
    pub const THREAD_ID_IN_GROUP: u32 = 34;
    pub const INPUT_COVERAGE_MASK: u32 = 35;
    pub const THREAD_ID_IN_GROUP_FLAT: u32 = 36;
    pub const INPUT_GS_INSTANCE_ID: u32 = 37;
    pub const OUTPUT_DEPTH_GE: u32 = 38;
    pub const OUTPUT_DEPTH_LE: u32 = 39;
}

pub mod op {
    pub const CUSTOMDATA: u32 = 53;
    pub const DCL_RESOURCE: u32 = 88;
    pub const DCL_CONSTANT_BUFFER: u32 = 89;
    pub const DCL_SAMPLER: u32 = 90;
    pub const DCL_INDEX_RANGE: u32 = 91;
    pub const DCL_GS_OUTPUT_TOPOLOGY: u32 = 92;
    pub const DCL_GS_INPUT_PRIMITIVE: u32 = 93;
    pub const DCL_MAX_OUTPUT_VERTEX_COUNT: u32 = 94;
    pub const DCL_INPUT: u32 = 95;
    pub const DCL_INPUT_SGV: u32 = 96;
    pub const DCL_INPUT_SIV: u32 = 97;
    pub const DCL_INPUT_PS: u32 = 98;
    pub const DCL_INPUT_PS_SGV: u32 = 99;
    pub const DCL_INPUT_PS_SIV: u32 = 100;
    pub const DCL_OUTPUT: u32 = 101;
    pub const DCL_OUTPUT_SGV: u32 = 102;
    pub const DCL_OUTPUT_SIV: u32 = 103;
    pub const DCL_TEMPS: u32 = 104;
    pub const DCL_INDEXABLE_TEMP: u32 = 105;
    pub const DCL_GLOBAL_FLAGS: u32 = 106;
    pub const DCL_STREAM: u32 = 143;
    pub const DCL_INPUT_CONTROL_POINT_COUNT: u32 = 147;
    pub const DCL_OUTPUT_CONTROL_POINT_COUNT: u32 = 148;
    pub const DCL_TESS_DOMAIN: u32 = 149;
    pub const DCL_TESS_PARTITIONING: u32 = 150;
    pub const DCL_TESS_OUTPUT_PRIMITIVE: u32 = 151;
    pub const DCL_HS_MAX_TESSFACTOR: u32 = 152;
    pub const DCL_HS_FORK_INSTANCE_COUNT: u32 = 153;
    pub const DCL_HS_JOIN_INSTANCE_COUNT: u32 = 154;
    pub const DCL_THREAD_GROUP: u32 = 155;
    pub const DCL_UAV_TYPED: u32 = 156;
    pub const DCL_UAV_RAW: u32 = 157;
    pub const DCL_UAV_STRUCTURED: u32 = 158;
    pub const DCL_TGSM_RAW: u32 = 159;
    pub const DCL_TGSM_STRUCTURED: u32 = 160;
    pub const DCL_RESOURCE_RAW: u32 = 161;
    pub const DCL_RESOURCE_STRUCTURED: u32 = 162;
    pub const DCL_GS_INSTANCE_COUNT: u32 = 206;
}

/// Opcodes whose instruction carries no operands at all, or only raw tokens.
fn raw_layout(opcode: u32) -> Option<(usize, usize)> {
    // (operands before raw tokens, raw tokens): None means "all operands".
    use op::*;
    Some(match opcode {
        DCL_TEMPS | DCL_GLOBAL_FLAGS | DCL_GS_OUTPUT_TOPOLOGY | DCL_GS_INPUT_PRIMITIVE
        | DCL_MAX_OUTPUT_VERTEX_COUNT | DCL_INPUT_CONTROL_POINT_COUNT | DCL_OUTPUT_CONTROL_POINT_COUNT
        | DCL_TESS_DOMAIN | DCL_TESS_PARTITIONING | DCL_TESS_OUTPUT_PRIMITIVE | DCL_HS_MAX_TESSFACTOR
        | DCL_HS_FORK_INSTANCE_COUNT | DCL_HS_JOIN_INSTANCE_COUNT | DCL_GS_INSTANCE_COUNT => (0, usize::MAX),
        DCL_THREAD_GROUP => (0, 3),
        DCL_INDEXABLE_TEMP => (0, 3),
        DCL_RESOURCE => (1, 1),
        DCL_UAV_TYPED => (1, 1),
        DCL_RESOURCE_STRUCTURED | DCL_UAV_STRUCTURED => (1, 1),
        DCL_TGSM_RAW => (1, 1),
        DCL_TGSM_STRUCTURED => (1, 2),
        DCL_INDEX_RANGE => (1, 1),
        DCL_INPUT_SGV | DCL_INPUT_SIV | DCL_INPUT_PS_SGV | DCL_INPUT_PS_SIV | DCL_OUTPUT_SGV | DCL_OUTPUT_SIV => (1, 1),
        _ => return None,
    })
}

struct Reader<'a> {
    t: &'a [u32],
    at: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> Result<u32, String> {
        let v = *self.t.get(self.at).ok_or("ran past the instruction")?;
        self.at += 1;
        Ok(v)
    }

    fn operand(&mut self) -> Result<Operand, String> {
        let tok = self.next()?;
        let comps = match tok & 3 {
            0 => Comps::None,
            1 => Comps::One,
            2 => match (tok >> 2) & 3 {
                0 => Comps::Mask(((tok >> 4) & 0xf) as u8),
                1 => Comps::Swizzle([
                    ((tok >> 4) & 3) as u8,
                    ((tok >> 6) & 3) as u8,
                    ((tok >> 8) & 3) as u8,
                    ((tok >> 10) & 3) as u8,
                ]),
                2 => Comps::Select(((tok >> 4) & 3) as u8),
                m => return Err(format!("component selection mode {m}")),
            },
            n => return Err(format!("component count kind {n}")),
        };
        let ty = (tok >> 12) & 0xff;
        let dims = ((tok >> 20) & 3) as usize;
        let mut modifier = Modifier::None;
        let mut extended = tok >> 31 != 0;
        while extended {
            let e = self.next()?;
            if e & 0x3f == 1 {
                modifier = match (e >> 6) & 0xff {
                    0 => Modifier::None,
                    1 => Modifier::Neg,
                    2 => Modifier::Abs,
                    3 => Modifier::AbsNeg,
                    m => return Err(format!("operand modifier {m}")),
                };
            }
            extended = e >> 31 != 0;
        }
        let mut imm = vec![];
        if ty == optype::IMM32 || ty == optype::IMM64 {
            let n = match comps {
                Comps::One => 1,
                _ => 4,
            } * if ty == optype::IMM64 { 2 } else { 1 };
            for _ in 0..n {
                imm.push(self.next()?);
            }
        }
        let mut index = vec![];
        for d in 0..dims {
            let rep = (tok >> (22 + 3 * d)) & 7;
            index.push(match rep {
                0 => Index::Imm(self.next()?),
                1 => {
                    let hi = self.next()?;
                    let lo = self.next()?;
                    if hi != 0 {
                        return Err("64-bit index".into());
                    }
                    Index::Imm(lo)
                }
                2 => Index::Rel(Box::new(self.operand()?)),
                3 => {
                    let i = self.next()?;
                    Index::ImmPlusRel(i, Box::new(self.operand()?))
                }
                r => return Err(format!("index representation {r}")),
            });
        }
        Ok(Operand { ty, comps, index, modifier, imm })
    }
}

/// Decodes the whole program. Fails with the first instruction it can't account for.
pub fn decode(tokens: &[u32]) -> Result<Vec<Instr>, String> {
    let mut out = vec![];
    let mut at = 0;
    while at < tokens.len() {
        let t = tokens[at];
        let opcode = t & 0x7ff;
        if opcode == op::CUSTOMDATA {
            let len = *tokens.get(at + 1).ok_or("customdata length")? as usize;
            let class = (t >> 11) & 0x1fffff;
            let body = tokens.get(at + 2..at + len).ok_or("customdata body")?.to_vec();
            out.push(Instr { op: opcode, control: class, saturate: false, ext: vec![], operands: vec![], raw: body });
            at += len;
            continue;
        }
        let len = ((t >> 24) & 0x7f) as usize;
        if len == 0 || at + len > tokens.len() {
            return Err(format!("instruction {} at token {at} has length {len}", crate::opcode_name(opcode)));
        }
        let body = &tokens[at..at + len];
        let mut r = Reader { t: body, at: 1 };
        let mut ext = vec![];
        let mut extended = t >> 31 != 0;
        // Declarations reuse bit 31 for other meanings; only real instructions extend.
        if opcode >= op::DCL_RESOURCE && is_declaration(opcode) {
            extended = false;
        }
        while extended {
            let e = r.next()?;
            ext.push(e);
            extended = e >> 31 != 0;
        }
        let mut operands = vec![];
        let mut raw = vec![];
        match raw_layout(opcode) {
            Some((n_ops, n_raw)) => {
                for _ in 0..n_ops {
                    operands.push(r.operand()?);
                }
                let n_raw = n_raw.min(len - r.at);
                for _ in 0..n_raw {
                    raw.push(r.next()?);
                }
            }
            None if opcode == op::DCL_CONSTANT_BUFFER || opcode == op::DCL_SAMPLER => {
                operands.push(r.operand()?);
            }
            None if opcode == 0x35 + 0 => unreachable!(),
            None => {
                while r.at < len {
                    operands.push(r.operand()?);
                }
            }
        }
        if r.at != len {
            return Err(format!(
                "{} at token {at}: decoded {} of {len} tokens",
                crate::opcode_name(opcode),
                r.at
            ));
        }
        out.push(Instr {
            op: opcode,
            control: (t >> 11) & 0x1fff,
            saturate: (t >> 13) & 1 != 0,
            ext,
            operands,
            raw,
        });
        at += len;
    }
    Ok(out)
}

pub fn is_declaration(opcode: u32) -> bool {
    matches!(opcode, 88..=106 | 143..=162 | 206)
}
