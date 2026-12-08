//! DXBC-to-SPIR-V translator entry point, public binding/output types, Options, and module orchestration.
//! Registers are kept as untyped `uvec4` and bitcast per instruction; descriptor set = stage (compute 0),
//! constant buffer b -> b, sampler s -> 16 + s, texture t -> 32 + t, UAV u -> 160 + u.
mod alu;
mod ctx;
mod io;
mod mem;
mod tex;

pub use tex::SPEC_RASTERIZER_SAMPLES;

use crate::decode::{self, op, optype, Comps, Index, Instr, Modifier, Operand};
use crate::sig::{self, Element};
use rspirv::dr::{Builder, Operand as Op};
use rspirv::spirv::{self, Word};
use std::collections::HashMap;

pub const BINDING_SAMPLER: u32 = 16;
pub const BINDING_TEXTURE: u32 = 32;
pub const BINDING_UAV: u32 = 160;

/// `FPrimitiveUniformShaderParameters` size in 16-byte registers (272 bytes).
pub const PRIMITIVE_UB_VEC4S: u32 = 17;
/// Maximum instances packed into one 64 KB Vulkan uniform buffer (`240 * 272 = 65,280 <= 65,536`).
pub const MAX_INSTANCES_PER_BATCH: u32 = 240;

#[derive(Debug)]
pub struct Error(pub String);
impl From<rspirv::dr::Error> for Error {
    fn from(e: rspirv::dr::Error) -> Self {
        Error(format!("builder: {e:?}"))
    }
}
impl From<&str> for Error {
    fn from(e: &str) -> Self {
        Error(e.to_string())
    }
}
impl From<String> for Error {
    fn from(e: String) -> Self {
        Error(e)
    }
}
type R<T> = Result<T, Error>;

fn bail<T>(s: impl Into<String>) -> R<T> {
    Err(Error(s.into()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    F,
    I,
    U,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub set: u32,
    pub binding: u32,
    pub kind: BindingKind,
    /// The D3D register (b#, s#, t#, u#) this binding stands for.
    pub slot: u32,
    /// D3D resource dimension for images and texel buffers (0 otherwise).
    pub dim: u32,
    /// Component type for images and texel buffers.
    pub ty: Ty,
    /// Bytes per element for structured buffers, 0 for raw.
    pub stride: u32,
    /// For constant buffers: size in 16-byte registers.
    pub size: u32,
    /// For UAVs: how the shader uses it (ACCESS_* bits). D3D11 only allows typed loads
    /// and atomics on single-channel 32-bit formats, so this tells a backend (or test)
    /// which formats the game must have bound.
    pub access: u8,
}

pub const ACCESS_READ: u8 = 1;
pub const ACCESS_WRITE: u8 = 2;
pub const ACCESS_ATOMIC: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    UniformBuffer,
    Sampler,
    SampledImage,
    UniformTexelBuffer,
    StorageImage,
    StorageTexelBuffer,
    StorageBuffer,
}

#[derive(Clone)]
pub struct Translated {
    pub words: Vec<u32>,
    pub stage: usize,
    pub bindings: Vec<Binding>,
    pub thread_group: [u32; 3],
    /// User (non-built-in) inputs and outputs by location, with their types: what the
    /// backend's vertex layouts, render target formats and stage linking must match.
    pub inputs: Vec<(u32, Ty)>,
    pub outputs: Vec<(u32, Ty)>,
    /// How the shader reads each constant: (cb slot, register) -> (components read as
    /// float, components read as integer), as bit masks. Raw moves count as neither.
    /// Lets a test fill a constant buffer with values of the kind each word holds.
    pub constant_types: HashMap<(u32, u32), (u8, u8)>,
    /// If `Options::instance_primitive_ub` widened a Vertex Shader `Primitive` constant
    /// buffer (17 vec4s) for automatic GPU instancing, its D3D `cb#` slot.
    pub instanced_primitive_slot: Option<u32>,
}

#[derive(Clone, Copy)]
struct Tex {
    var: Word,
    img_ty: Word,
    sampled: Ty,
    dim: u32,
    /// Coordinate component count (without array layer for arrays it is included).
    coords: u32,
    is_buffer: bool,
    ms: bool,
    arrayed: bool,
}

#[derive(Clone, Copy)]
enum Mem {
    /// Storage buffer of u32 words (raw or structured), or workgroup array.
    /// `len`: word count of a workgroup array (index clamped), 0 for storage buffers
    /// (Vulkan's robust buffer access bounds those).
    Words { var: Word, ptr_ty: Word, stride: u32, in_struct: bool, len: u32 },
    Image(Tex),
}

enum Cf {
    If { merge: Word, else_label: Word, has_else: bool },
    Loop { header: Word, cont: Word, merge: Word },
    Switch { merge: Word, labels: Vec<Word>, next: usize },
}

struct Ctx {
    b: Builder,
    glsl: Word,
    stage: usize,
    t_bool: Word,
    t_f: Word,
    t_i: Word,
    t_u: Word,
    v4: [Word; 3],
    v4b: Word,
    consts: HashMap<(Word, u32), Word>,
    temps: Vec<Word>,
    xtemps: HashMap<u32, (Word, u32)>,
    in_arr: Option<(Word, u32)>,
    /// Geometry shaders: vertices per input primitive and input registers per vertex;
    /// input register `r` of vertex `v` sits at `v * regs + r` in `in_arr`.
    gs_in: Option<(u32, u32)>,
    out_arr: Option<(Word, u32)>,
    out_depth: Option<Word>,
    /// oMask: the SampleMask output, an int[1].
    out_mask: Option<Word>,
    cbs: HashMap<u32, Word>,
    icb: Option<(Word, u32)>,
    samplers: HashMap<u32, Word>,
    texs: HashMap<u32, Tex>,
    mems: HashMap<(u32, u32), Mem>,
    builtins: HashMap<u32, (Word, Ty, u32)>,
    interface: Vec<Word>,
    prologue: Vec<(Word, io::Source)>,
    /// Output register, variable, type, and for scalar builtins (Layer) the component.
    epilogue: Vec<(u32, Word, Ty, Option<u32>)>,
    cf: Vec<Cf>,
    terminated: bool,
    bindings: Vec<Binding>,
    user_inputs: Vec<(u32, Ty)>,
    user_outputs: Vec<(u32, Ty)>,
    uav_access: HashMap<u32, u8>,
    set: u32,
    thread_group: [u32; 3],
    /// (cap, flag buffer var, iteration counter shared by all loops)
    guard: Option<(u32, Word, Word)>,
    /// Loops opened so far, so a guard hit can say which loop ran away.
    loops: u32,
    constant_types: HashMap<(u32, u32), (u8, u8)>,
    /// False while an instruction moves bits without a type (mov, movc).
    typed_reads: bool,
    builtin_vars: HashMap<(u32, u32), Word>,
    /// Test-only: (buffer, vertex index) to copy every output register to.
    capture: Option<(Word, Word)>,
    /// The position output whose y the epilogue negates (`Options::flip_y`).
    flip_pos: Option<Word>,
    flip_y: bool,
    instance_primitive_ub: bool,
    exclude_cb_mask: u32,
    has_instance_id: bool,
    instanced_prim_cb: Option<(u32, Word)>,
}

const GLSL_ROUND_EVEN: u32 = 2;
const GLSL_TRUNC: u32 = 3;
const GLSL_FLOOR: u32 = 8;
const GLSL_CEIL: u32 = 9;
const GLSL_FRACT: u32 = 10;
const GLSL_SIN: u32 = 13;
const GLSL_COS: u32 = 14;
const GLSL_EXP2: u32 = 29;
const GLSL_LOG2: u32 = 30;
const GLSL_SQRT: u32 = 31;
const GLSL_INVERSE_SQRT: u32 = 32;
const GLSL_SMIN: u32 = 39;
const GLSL_UMIN: u32 = 38;
const GLSL_SMAX: u32 = 42;
const GLSL_UMAX: u32 = 41;
const GLSL_FCLAMP: u32 = 43;
const GLSL_PACK_HALF_2X16: u32 = 58;
const GLSL_UNPACK_HALF_2X16: u32 = 62;
const GLSL_NMIN: u32 = 79;
const GLSL_NMAX: u32 = 80;
const GLSL_NCLAMP: u32 = 81;


fn component_ty(ct: u32) -> Ty {
    match ct {
        1 => Ty::U,
        2 => Ty::I,
        _ => Ty::F,
    }
}

/// D3D resource dimension -> (SPIR-V dim, coordinate count, arrayed, ms, buffer).
fn dim_info(d: u32) -> R<(spirv::Dim, u32, bool, bool, bool)> {
    use spirv::Dim::*;
    Ok(match d {
        1 => (DimBuffer, 1, false, false, true),
        2 => (Dim1D, 1, false, false, false),
        3 => (Dim2D, 2, false, false, false),
        4 => (Dim2D, 2, false, true, false),
        5 => (Dim3D, 3, false, false, false),
        6 => (DimCube, 3, false, false, false),
        7 => (Dim1D, 2, true, false, false),
        8 => (Dim2D, 3, true, false, false),
        9 => (Dim2D, 3, true, true, false),
        10 => (DimCube, 4, true, false, false),
        _ => return bail(format!("resource dimension {d}")),
    })
}

fn return_ty(token: u32) -> Ty {
    match token & 0xf {
        3 => Ty::I,
        4 => Ty::U,
        _ => Ty::F,
    }
}

/// Test-only settings. `loop_guard`: an invocation's loops together may run this many
/// iterations; past that, every loop breaks and the counter at `BINDING_LOOP_GUARD` is
/// bumped. One budget for all loops, so nested loops can't multiply it: a shader fed
/// synthetic data must never hang the GPU (that resets the display driver for every
/// running game).
#[derive(Clone, Copy, Default)]
pub struct Options {
    pub loop_guard: Option<u32>,
    /// With `loop_guard`: after this instruction (index as `dump` lists it, from 0) the
    /// first invocation to get there writes its registers to the guard buffer at
    /// `PROBE_WORD`. For finding where a translation goes wrong.
    pub probe: Option<usize>,
    /// Vertex shaders: also write every output register, as D3D computed it, to the
    /// buffer at `BINDING_CAPTURE` (vertex v, register r at uvec4 index v * regs + r),
    /// so a test can read vertex shader results without rasterizing them.
    pub capture: bool,
    /// Negate the y of the position a vertex or geometry shader outputs. Unreal's own
    /// Vulkan renderer sets viewports with positive height and expects its shaders to
    /// flip, as its HLSL cross-compiler does; D3D's clip space has y up.
    pub flip_y: bool,
    /// Vertex shaders: widen the first non-excluded constant buffer with `size <= 17` vec4s
    /// (the per-object `Primitive` uniform buffer) to `MAX_INSTANCES_PER_BATCH * 17` vec4s
    /// and index it by `gl_InstanceIndex * 17 + reg` when the shader does not read `SV_InstanceID`.
    pub instance_primitive_ub: bool,
    /// Bitmask of D3D `cb#` slots excluded from `instance_primitive_ub` (bit 0 when `$Globals`
    /// is present, plus `resource_table_bits` for uniform buffers carrying textures/samplers).
    pub exclude_cb_mask: u32,
}

pub const BINDING_CAPTURE: u32 = 254;

/// Where a probe writes in the guard buffer: a claim word, then r0.xyzw, r1.xyzw, ...
pub const PROBE_WORD: u32 = 1024;

pub const BINDING_LOOP_GUARD: u32 = 255;

pub fn translate(container: &[u8]) -> R<Translated> {
    translate_with(container, Options::default())
}

pub fn translate_with(container: &[u8], opts: Options) -> R<Translated> {
    let prog = crate::program(container).ok_or("no shader program")?;
    let sigs = sig::read(container);
    let ins = decode::decode(&prog.tokens)?;
    let stage = prog.stage;
    let model = match stage {
        0 => spirv::ExecutionModel::Fragment,
        1 => spirv::ExecutionModel::Vertex,
        2 => spirv::ExecutionModel::Geometry,
        5 => spirv::ExecutionModel::GLCompute,
        s => return bail(format!("{} shaders not supported yet", crate::STAGES.get(s).unwrap_or(&"unknown"))),
    };

    let mut b = Builder::new();
    b.set_version(1, 3);
    for cap in [
        spirv::Capability::Shader,
        spirv::Capability::ImageQuery,
        spirv::Capability::SampledBuffer,
        spirv::Capability::ImageBuffer,
        spirv::Capability::Sampled1D,
        spirv::Capability::Image1D,
        spirv::Capability::StorageImageReadWithoutFormat,
        spirv::Capability::StorageImageWriteWithoutFormat,
        spirv::Capability::DerivativeControl,
        spirv::Capability::SampledCubeArray,
        spirv::Capability::ImageGatherExtended,
        spirv::Capability::DrawParameters,
    ] {
        b.capability(cap);
    }
    // D3D11 flushes 32-bit denormals to zero; Vulkan keeps them unless asked.
    b.capability(spirv::Capability::DenormFlushToZero);
    if stage == 2 {
        b.capability(spirv::Capability::Geometry);
    }
    // D3D11 keeps infinities and NaN (inf * 0 is NaN); without this mode Vulkan
    // compilers may assume neither exists and fold x * 0 to 0.
    b.capability(spirv::Capability::SignedZeroInfNanPreserve);
    b.extension("SPV_KHR_float_controls");
    let glsl = b.ext_inst_import("GLSL.std.450");
    b.memory_model(spirv::AddressingModel::Logical, spirv::MemoryModel::GLSL450);
    let void = b.type_void();
    let t_bool = b.type_bool();
    let t_f = b.type_float(32, None);
    let t_i = b.type_int(32, 1);
    let t_u = b.type_int(32, 0);
    let v4 = [b.type_vector(t_f, 4), b.type_vector(t_i, 4), b.type_vector(t_u, 4)];
    let v4b = b.type_vector(t_bool, 4);
    let set = if stage == 5 { 0 } else { stage as u32 };
    let mut c = Ctx {
        b,
        glsl,
        stage,
        t_bool,
        t_f,
        t_i,
        t_u,
        v4,
        v4b,
        consts: HashMap::new(),
        temps: vec![],
        xtemps: HashMap::new(),
        in_arr: None,
        gs_in: None,
        out_arr: None,
        out_depth: None,
        out_mask: None,
        cbs: HashMap::new(),
        icb: None,
        samplers: HashMap::new(),
        texs: HashMap::new(),
        mems: HashMap::new(),
        builtins: HashMap::new(),
        interface: vec![],
        prologue: vec![],
        epilogue: vec![],
        cf: vec![],
        terminated: false,
        bindings: vec![],
        user_inputs: vec![],
        user_outputs: vec![],
        uav_access: HashMap::new(),
        set,
        thread_group: [1, 1, 1],
        guard: None,
        loops: 0,
        constant_types: HashMap::new(),
        typed_reads: true,
        builtin_vars: HashMap::new(),
        capture: None,
        flip_pos: None,
        flip_y: opts.flip_y,
        instance_primitive_ub: opts.instance_primitive_ub,
        exclude_cb_mask: opts.exclude_cb_mask,
        has_instance_id: false,
        instanced_prim_cb: None,
    };
    let mut early_depth = false;
    io::declare_io(&mut c, &sigs.inputs, &sigs.outputs, &ins)?;

    // Declarations come first in the stream; everything global is made before main.
    let mut body_start = 0;
    for (k, i) in ins.iter().enumerate() {
        if !decode::is_declaration(i.op) && i.op != op::CUSTOMDATA {
            body_start = k;
            break;
        }
        io::declare(&mut c, i, &mut early_depth)?;
        body_start = k + 1;
    }

    if opts.capture && stage == 1 {
        use spirv::StorageClass::{Input, StorageBuffer};
        let u4 = c.vec(Ty::U);
        let sid = c.b.id();
        let rt = c.b.type_runtime_array(u4);
        c.b.decorate(rt, spirv::Decoration::ArrayStride, [Op::LiteralBit32(16)]);
        let st = c.b.type_struct_id(Some(sid), [rt]);
        c.b.decorate(st, spirv::Decoration::Block, []);
        c.b.member_decorate(st, 0, spirv::Decoration::Offset, [Op::LiteralBit32(0)]);
        let p = c.ptr(StorageBuffer, st);
        let buf = c.b.variable(p, None, StorageBuffer, None);
        io::decorate_binding(&mut c, buf, io::binding(BINDING_CAPTURE, BindingKind::StorageBuffer, u32::MAX));
        let ti = c.t_i;
        let vid = io::builtin_var(&mut c, Input, ti, spirv::BuiltIn::VertexIndex);
        c.capture = Some((buf, vid));
    }
    if let Some(cap) = opts.loop_guard {
        use spirv::StorageClass::{Private, StorageBuffer};
        let tu = c.t_u;
        let sid = c.b.id();
        let rt = c.b.type_runtime_array(tu);
        c.b.decorate(rt, spirv::Decoration::ArrayStride, [Op::LiteralBit32(4)]);
        let st = c.b.type_struct_id(Some(sid), [rt]);
        c.b.decorate(st, spirv::Decoration::Block, []);
        c.b.member_decorate(st, 0, spirv::Decoration::Offset, [Op::LiteralBit32(0)]);
        let p = c.ptr(StorageBuffer, st);
        let flag = c.b.variable(p, None, StorageBuffer, None);
        io::decorate_binding(&mut c, flag, io::binding(BINDING_LOOP_GUARD, BindingKind::StorageBuffer, u32::MAX));
        let pu = c.ptr(Private, tu);
        let zero = c.cu(0);
        let counter = c.b.variable(pu, None, Private, Some(zero));
        c.guard = Some((cap, flag, counter));
    }
    let fn_ty = c.b.type_function(void, []);
    let main = c.b.begin_function(void, None, spirv::FunctionControl::NONE, fn_ty)?;
    c.b.begin_block(None)?;
    io::prologue(&mut c)?;
    let mut k = body_start;
    while k < ins.len() {
        alu::emit(&mut c, &ins, k)?;
        if opts.probe == Some(k) && c.guard.is_some() {
            c.ensure_block()?;
            c.record(PROBE_WORD, k as u32)?;
        }
        k += 1;
    }
    if !c.terminated {
        c.ret()?;
    }
    c.b.end_function()?;
    let iface = c.interface.clone();
    c.b.entry_point(model, main, "main", iface);
    c.b.execution_mode(main, spirv::ExecutionMode::DenormFlushToZero, [32]);
    c.b.execution_mode(main, spirv::ExecutionMode::SignedZeroInfNanPreserve, [32]);
    match model {
        spirv::ExecutionModel::Fragment => {
            c.b.execution_mode(main, spirv::ExecutionMode::OriginUpperLeft, []);
            if c.out_depth.is_some() {
                c.b.execution_mode(main, spirv::ExecutionMode::DepthReplacing, []);
            }
            if early_depth {
                c.b.execution_mode(main, spirv::ExecutionMode::EarlyFragmentTests, []);
            }
        }
        spirv::ExecutionModel::GLCompute => {
            let g = c.thread_group;
            c.b.execution_mode(main, spirv::ExecutionMode::LocalSize, g);
        }
        spirv::ExecutionModel::Geometry => {
            use spirv::ExecutionMode as M;
            let ctl = |o: u32| ins.iter().find(|i| i.op == o).map(|i| i.control & 0x3f);
            let input = match ctl(op::DCL_GS_INPUT_PRIMITIVE) {
                Some(1) => M::InputPoints,
                Some(2) => M::InputLines,
                Some(6) => M::InputLinesAdjacency,
                Some(7) => M::InputTrianglesAdjacency,
                _ => M::Triangles,
            };
            let output = match ctl(op::DCL_GS_OUTPUT_TOPOLOGY) {
                Some(1) => M::OutputPoints,
                Some(3) => M::OutputLineStrip,
                _ => M::OutputTriangleStrip,
            };
            let raw = |o: u32| ins.iter().find(|i| i.op == o).and_then(|i| i.raw.first().copied());
            let max = raw(op::DCL_MAX_OUTPUT_VERTEX_COUNT).unwrap_or(1).max(1);
            let instances = raw(op::DCL_GS_INSTANCE_COUNT).unwrap_or(1).max(1);
            c.b.execution_mode(main, input, []);
            c.b.execution_mode(main, output, []);
            c.b.execution_mode(main, M::OutputVertices, [max]);
            c.b.execution_mode(main, M::Invocations, [instances]);
        }
        _ => {}
    }
    use rspirv::binary::Assemble;
    let thread_group = c.thread_group;
    let mut bindings = std::mem::take(&mut c.bindings);
    for b in &mut bindings {
        let is_uav = matches!(b.kind, BindingKind::StorageImage | BindingKind::StorageTexelBuffer)
            || (b.kind == BindingKind::StorageBuffer && b.binding >= BINDING_UAV && b.binding != BINDING_LOOP_GUARD);
        if is_uav {
            b.access = c.uav_access.get(&b.slot).copied().unwrap_or(0);
        }
    }
    let (inputs, outputs) = (std::mem::take(&mut c.user_inputs), std::mem::take(&mut c.user_outputs));
    let constant_types = std::mem::take(&mut c.constant_types);
    let instanced_primitive_slot = c.instanced_prim_cb.map(|(s, _)| s);
    Ok(Translated { words: c.b.module().assemble(), stage, bindings, thread_group, inputs, outputs, constant_types, instanced_primitive_slot })
}

