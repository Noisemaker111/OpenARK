//! Complete UE 4.5 / ASE Kismet bytecode opcode and cast-token definitions.
//!
//! Verified directly against `ShooterGameServer.pdb` (`EExprToken`, `ECastToken`, and
//! `UStruct::SerializeExpr` at 0x1f811e0). Includes both ASE custom tokens:
//! - `0x64` (`EX_DoubleConst`, `UObject::execDoubleConst` at 0x1fc2680)
//! - `0x65` (`EX_StringLocConst`, `UObject::execStringLocConst` at 0x1fc2860)

use ark_package::script::{Arg, Expr, Script};

/// Every Kismet bytecode token supported by UE 4.5 / ASE.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Opcode {
    LocalVariable = 0x00,
    InstanceVariable = 0x01,
    DefaultVariable = 0x02,
    Return = 0x04,
    Jump = 0x06,
    JumpIfNot = 0x07,
    Assert = 0x09,
    Nothing = 0x0b,
    Let = 0x0f,
    ClassContext = 0x12,
    MetaCast = 0x13,
    LetBool = 0x14,
    EndParmValue = 0x15,
    EndFunctionParms = 0x16,
    SelfObj = 0x17,
    Skip = 0x18,
    Context = 0x19,
    ContextFailSilent = 0x1a,
    VirtualFunction = 0x1b,
    FinalFunction = 0x1c,
    IntConst = 0x1d,
    FloatConst = 0x1e,
    StringConst = 0x1f,
    ObjectConst = 0x20,
    NameConst = 0x21,
    RotationConst = 0x22,
    VectorConst = 0x23,
    ByteConst = 0x24,
    IntZero = 0x25,
    IntOne = 0x26,
    True = 0x27,
    False = 0x28,
    TextConst = 0x29,
    NoObject = 0x2a,
    TransformConst = 0x2b,
    IntConstByte = 0x2c,
    NoInterface = 0x2d,
    DynamicCast = 0x2e,
    StructConst = 0x2f,
    EndStructConst = 0x30,
    SetArray = 0x31,
    EndArray = 0x32,
    UnicodeStringConst = 0x34,
    PrimitiveCast = 0x38,
    StructMemberContext = 0x42,
    LetMulticastDelegate = 0x43,
    LetDelegate = 0x44,
    LocalOutVariable = 0x48,
    DeprecatedOp4A = 0x4a,
    InstanceDelegate = 0x4b,
    PushExecutionFlow = 0x4c,
    PopExecutionFlow = 0x4d,
    ComputedJump = 0x4e,
    PopExecutionFlowIfNot = 0x4f,
    Breakpoint = 0x50,
    InterfaceContext = 0x51,
    ObjToInterfaceCast = 0x52,
    EndOfScript = 0x53,
    CrossInterfaceCast = 0x54,
    SwitchValue = 0x56,
    ArrayGetByRef = 0x57,
    ArrayConst = 0x58,
    WireTracepoint = 0x5a,
    SkipOffsetConst = 0x5b,
    AddMulticastDelegate = 0x5c,
    ClearMulticastDelegate = 0x5d,
    Tracepoint = 0x5e,
    LetObj = 0x5f,
    LetWeakObjPtr = 0x60,
    BindDelegate = 0x61,
    RemoveMulticastDelegate = 0x62,
    CallMulticastDelegate = 0x63,
    DoubleConst = 0x64,
    StringLocConst = 0x65,
}

impl Opcode {
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0x00 => Self::LocalVariable,
            0x01 => Self::InstanceVariable,
            0x02 => Self::DefaultVariable,
            0x04 => Self::Return,
            0x06 => Self::Jump,
            0x07 => Self::JumpIfNot,
            0x09 => Self::Assert,
            0x0b => Self::Nothing,
            0x0f => Self::Let,
            0x12 => Self::ClassContext,
            0x13 => Self::MetaCast,
            0x14 => Self::LetBool,
            0x15 => Self::EndParmValue,
            0x16 => Self::EndFunctionParms,
            0x17 => Self::SelfObj,
            0x18 => Self::Skip,
            0x19 => Self::Context,
            0x1a => Self::ContextFailSilent,
            0x1b => Self::VirtualFunction,
            0x1c => Self::FinalFunction,
            0x1d => Self::IntConst,
            0x1e => Self::FloatConst,
            0x1f => Self::StringConst,
            0x20 => Self::ObjectConst,
            0x21 => Self::NameConst,
            0x22 => Self::RotationConst,
            0x23 => Self::VectorConst,
            0x24 => Self::ByteConst,
            0x25 => Self::IntZero,
            0x26 => Self::IntOne,
            0x27 => Self::True,
            0x28 => Self::False,
            0x29 => Self::TextConst,
            0x2a => Self::NoObject,
            0x2b => Self::TransformConst,
            0x2c => Self::IntConstByte,
            0x2d => Self::NoInterface,
            0x2e => Self::DynamicCast,
            0x2f => Self::StructConst,
            0x30 => Self::EndStructConst,
            0x31 => Self::SetArray,
            0x32 => Self::EndArray,
            0x34 => Self::UnicodeStringConst,
            0x38 => Self::PrimitiveCast,
            0x42 => Self::StructMemberContext,
            0x43 => Self::LetMulticastDelegate,
            0x44 => Self::LetDelegate,
            0x48 => Self::LocalOutVariable,
            0x4a => Self::DeprecatedOp4A,
            0x4b => Self::InstanceDelegate,
            0x4c => Self::PushExecutionFlow,
            0x4d => Self::PopExecutionFlow,
            0x4e => Self::ComputedJump,
            0x4f => Self::PopExecutionFlowIfNot,
            0x50 => Self::Breakpoint,
            0x51 => Self::InterfaceContext,
            0x52 => Self::ObjToInterfaceCast,
            0x53 => Self::EndOfScript,
            0x54 => Self::CrossInterfaceCast,
            0x56 => Self::SwitchValue,
            0x57 => Self::ArrayGetByRef,
            0x58 => Self::ArrayConst,
            0x5a => Self::WireTracepoint,
            0x5b => Self::SkipOffsetConst,
            0x5c => Self::AddMulticastDelegate,
            0x5d => Self::ClearMulticastDelegate,
            0x5e => Self::Tracepoint,
            0x5f => Self::LetObj,
            0x60 => Self::LetWeakObjPtr,
            0x61 => Self::BindDelegate,
            0x62 => Self::RemoveMulticastDelegate,
            0x63 => Self::CallMulticastDelegate,
            0x64 => Self::DoubleConst,
            0x65 => Self::StringLocConst,
            _ => return None,
        })
    }

    /// Official UE 4.5 / ASE token name from `ShooterGameServer.pdb`.
    pub fn name(self) -> &'static str {
        match self {
            Self::LocalVariable => "EX_LocalVariable",
            Self::InstanceVariable => "EX_InstanceVariable",
            Self::DefaultVariable => "EX_DefaultVariable",
            Self::Return => "EX_Return",
            Self::Jump => "EX_Jump",
            Self::JumpIfNot => "EX_JumpIfNot",
            Self::Assert => "EX_Assert",
            Self::Nothing => "EX_Nothing",
            Self::Let => "EX_Let",
            Self::ClassContext => "EX_ClassContext",
            Self::MetaCast => "EX_MetaCast",
            Self::LetBool => "EX_LetBool",
            Self::EndParmValue => "EX_EndParmValue",
            Self::EndFunctionParms => "EX_EndFunctionParms",
            Self::SelfObj => "EX_Self",
            Self::Skip => "EX_Skip",
            Self::Context => "EX_Context",
            Self::ContextFailSilent => "EX_Context_FailSilent",
            Self::VirtualFunction => "EX_VirtualFunction",
            Self::FinalFunction => "EX_FinalFunction",
            Self::IntConst => "EX_IntConst",
            Self::FloatConst => "EX_FloatConst",
            Self::StringConst => "EX_StringConst",
            Self::ObjectConst => "EX_ObjectConst",
            Self::NameConst => "EX_NameConst",
            Self::RotationConst => "EX_RotationConst",
            Self::VectorConst => "EX_VectorConst",
            Self::ByteConst => "EX_ByteConst",
            Self::IntZero => "EX_IntZero",
            Self::IntOne => "EX_IntOne",
            Self::True => "EX_True",
            Self::False => "EX_False",
            Self::TextConst => "EX_TextConst",
            Self::NoObject => "EX_NoObject",
            Self::TransformConst => "EX_TransformConst",
            Self::IntConstByte => "EX_IntConstByte",
            Self::NoInterface => "EX_NoInterface",
            Self::DynamicCast => "EX_DynamicCast",
            Self::StructConst => "EX_StructConst",
            Self::EndStructConst => "EX_EndStructConst",
            Self::SetArray => "EX_SetArray",
            Self::EndArray => "EX_EndArray",
            Self::UnicodeStringConst => "EX_UnicodeStringConst",
            Self::PrimitiveCast => "EX_PrimitiveCast",
            Self::StructMemberContext => "EX_StructMemberContext",
            Self::LetMulticastDelegate => "EX_LetMulticastDelegate",
            Self::LetDelegate => "EX_LetDelegate",
            Self::LocalOutVariable => "EX_LocalOutVariable",
            Self::DeprecatedOp4A => "EX_DeprecatedOp4A",
            Self::InstanceDelegate => "EX_InstanceDelegate",
            Self::PushExecutionFlow => "EX_PushExecutionFlow",
            Self::PopExecutionFlow => "EX_PopExecutionFlow",
            Self::ComputedJump => "EX_ComputedJump",
            Self::PopExecutionFlowIfNot => "EX_PopExecutionFlowIfNot",
            Self::Breakpoint => "EX_Breakpoint",
            Self::InterfaceContext => "EX_InterfaceContext",
            Self::ObjToInterfaceCast => "EX_ObjToInterfaceCast",
            Self::EndOfScript => "EX_EndOfScript",
            Self::CrossInterfaceCast => "EX_CrossInterfaceCast",
            Self::SwitchValue => "EX_SwitchValue",
            Self::ArrayGetByRef => "EX_ArrayGetByRef",
            Self::ArrayConst => "EX_ArrayConst",
            Self::WireTracepoint => "EX_WireTracepoint",
            Self::SkipOffsetConst => "EX_SkipOffsetConst",
            Self::AddMulticastDelegate => "EX_AddMulticastDelegate",
            Self::ClearMulticastDelegate => "EX_ClearMulticastDelegate",
            Self::Tracepoint => "EX_Tracepoint",
            Self::LetObj => "EX_LetObj",
            Self::LetWeakObjPtr => "EX_LetWeakObjPtr",
            Self::BindDelegate => "EX_BindDelegate",
            Self::RemoveMulticastDelegate => "EX_RemoveMulticastDelegate",
            Self::CallMulticastDelegate => "EX_CallMulticastDelegate",
            Self::DoubleConst => "EX_DoubleConst",
            Self::StringLocConst => "EX_StringLocConst",
        }
    }
}

/// `ECastToken` sub-opcodes used by `EX_PrimitiveCast (0x38)`.
///
/// Verified against `ShooterGameServer.pdb` (`ECastToken` enum).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CastToken {
    /// `CST_ObjectToInterface` (70 / 0x46)
    ObjectToInterface = 0x46,
    /// `CST_ObjectToBool` (71 / 0x47)
    ObjectToBool = 0x47,
    /// `CST_InterfaceToBool` (73 / 0x49)
    InterfaceToBool = 0x49,
}

impl CastToken {
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0x46 => Self::ObjectToInterface,
            0x47 => Self::ObjectToBool,
            0x49 => Self::InterfaceToBool,
            _ => return None,
        })
    }
}

/// Returns true when `ark-bpvm` executes this bytecode token.
pub fn is_supported_token(token: u8) -> bool {
    Opcode::from_byte(token).is_some()
}

/// Exact token-level coverage census across one or many scripts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenCensus {
    pub scripts_total: u64,
    pub scripts_with_code: u64,
    pub tokens_total: u64,
    pub tokens_supported: u64,
    pub counts: [u64; 256],
    pub cast_counts: [u64; 256],
}

impl Default for TokenCensus {
    fn default() -> Self {
        Self {
            scripts_total: 0,
            scripts_with_code: 0,
            tokens_total: 0,
            tokens_supported: 0,
            counts: [0; 256],
            cast_counts: [0; 256],
        }
    }
}

impl TokenCensus {
    pub fn record_script(&mut self, script: &Script) {
        self.scripts_total += 1;
        if script.memory_size > 0 {
            self.scripts_with_code += 1;
        }
        self.record_exprs(&script.exprs);
    }

    pub fn record_exprs(&mut self, exprs: &[Expr]) {
        for e in exprs {
            self.tokens_total += 1;
            self.counts[usize::from(e.token)] += 1;
            if is_supported_token(e.token) {
                self.tokens_supported += 1;
            }
            if e.token == Opcode::PrimitiveCast as u8
                && let Some(Arg::U8(cast_tok)) = e.args.first()
            {
                self.cast_counts[usize::from(*cast_tok)] += 1;
            }
            for a in &e.args {
                match a {
                    Arg::Expr(sub) => self.record_exprs(std::slice::from_ref(sub)),
                    Arg::Exprs(list) => self.record_exprs(list),
                    _ => {}
                }
            }
        }
    }

    pub fn merge(&mut self, other: &TokenCensus) {
        self.scripts_total += other.scripts_total;
        self.scripts_with_code += other.scripts_with_code;
        self.tokens_total += other.tokens_total;
        self.tokens_supported += other.tokens_supported;
        for i in 0..256 {
            self.counts[i] += other.counts[i];
            self.cast_counts[i] += other.cast_counts[i];
        }
    }

    pub fn coverage_percent(&self) -> f64 {
        if self.tokens_total == 0 {
            100.0
        } else {
            100.0 * (self.tokens_supported as f64) / (self.tokens_total as f64)
        }
    }

    pub fn unsupported_tokens(&self) -> Vec<(u8, u64)> {
        (0..=255u8).filter(|&t| self.counts[usize::from(t)] > 0 && !is_supported_token(t)).map(|t| (t, self.counts[usize::from(t)])).collect()
    }

    pub fn unsupported_casts(&self) -> Vec<(u8, u64)> {
        (0..=255u8).filter(|&c| self.cast_counts[usize::from(c)] > 0 && CastToken::from_byte(c).is_none()).map(|c| (c, self.cast_counts[usize::from(c)])).collect()
    }
}
