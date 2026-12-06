//! DXBC (shader model 5) -> SPIR-V for Vulkan.
//!
//! Registers are kept as untyped `uvec4` (the way DXBC treats them) and each
//! instruction bitcasts to the type it works in. Inputs and outputs go through
//! private `uvec4` arrays filled at entry and copied out at every return, so relative
//! addressing, masks and built-ins all work the same way.
//!
//! Binding scheme (shared with the Vulkan backend): descriptor set = stage (compute
//! uses 0); constant buffer b -> binding b, sampler s -> 16 + s, texture t -> 32 + t,
//! UAV u -> 160 + u.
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
    prologue: Vec<(Word, Source)>,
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

impl Ctx {
    fn c(&mut self, ty: Word, v: u32) -> Word {
        if let Some(&id) = self.consts.get(&(ty, v)) {
            return id;
        }
        let id = self.b.constant_bit32(ty, v);
        self.consts.insert((ty, v), id);
        id
    }
    fn cu(&mut self, v: u32) -> Word {
        let t = self.t_u;
        self.c(t, v)
    }
    fn ci(&mut self, v: i32) -> Word {
        let t = self.t_i;
        self.c(t, v as u32)
    }
    fn cf(&mut self, v: f32) -> Word {
        let t = self.t_f;
        self.c(t, v.to_bits())
    }
    fn scal(&self, t: Ty) -> Word {
        match t {
            Ty::F => self.t_f,
            Ty::I => self.t_i,
            Ty::U => self.t_u,
        }
    }
    fn vec(&self, t: Ty) -> Word {
        self.v4[t as usize]
    }
    fn splat(&mut self, t: Ty, v: u32) -> Word {
        let s = self.scal(t);
        let c = self.c(s, v);
        let key = (self.vec(t), v ^ 0x5a5a_0000);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let vt = self.vec(t);
        let id = self.b.constant_composite(vt, [c, c, c, c]);
        self.consts.insert(key, id);
        id
    }
    fn vec_n(&mut self, t: Ty, n: u32) -> Word {
        let s = self.scal(t);
        if n == 1 { s } else { self.b.type_vector(s, n) }
    }
    fn ptr(&mut self, sc: spirv::StorageClass, t: Word) -> Word {
        self.b.type_pointer(None, sc, t)
    }
    fn ensure_block(&mut self) -> R<()> {
        if self.terminated {
            self.b.begin_block(None)?;
            self.terminated = false;
        }
        Ok(())
    }
    fn branch(&mut self, target: Word) -> R<()> {
        if !self.terminated {
            self.b.branch(target)?;
            self.terminated = true;
        }
        Ok(())
    }
    fn label(&mut self, l: Word) -> R<()> {
        self.branch(l)?;
        self.b.begin_block(Some(l))?;
        self.terminated = false;
        Ok(())
    }

    /// D3D11 flushes 32-bit denormals to signed zero on the inputs of every float
    /// operation, comparisons included. The DenormFlushToZero mode covers arithmetic,
    /// but drivers compare denormals as-is, so a denormal reads as above zero.
    fn flush(&mut self, v: Word) -> R<Word> {
        let u4 = self.vec(Ty::U);
        let u = self.bitcast(v, Ty::F, Ty::U, 4)?;
        let exp_mask = self.splat(Ty::U, 0x7f80_0000);
        let sign_mask = self.splat(Ty::U, 0x8000_0000);
        let zero = self.splat(Ty::U, 0);
        let e = self.b.bitwise_and(u4, None, u, exp_mask)?;
        let tiny = self.b.i_equal(self.v4b, None, e, zero)?;
        let s = self.b.bitwise_and(u4, None, u, sign_mask)?;
        let r = self.b.select(u4, None, tiny, s, u)?;
        self.bitcast(r, Ty::U, Ty::F, 4)
    }

    /// Test-only: the first invocation to get here claims guard-buffer word `at` and
    /// writes `tag` and its registers after it.
    fn record(&mut self, at: u32, tag: u32) -> R<()> {
        let Some((_, flag, _)) = self.guard else { return Ok(()) };
        let tu = self.t_u;
        let tb = self.t_bool;
        let pt = self.ptr(spirv::StorageClass::StorageBuffer, tu);
        let z = self.cu(0);
        let one = self.cu(1);
        let w = self.cu(at);
        let p = self.b.access_chain(pt, None, flag, [z, w])?;
        let scope = self.cu(spirv::Scope::Device as u32);
        let old = self.b.atomic_i_add(tu, None, p, scope, z, one)?;
        let first = self.b.i_equal(tb, None, old, z)?;
        let (rec, done) = (self.b.id(), self.b.id());
        self.b.selection_merge(done, spirv::SelectionControl::NONE)?;
        self.b.branch_conditional(first, rec, done, [])?;
        self.b.begin_block(Some(rec))?;
        let tag = self.cu(tag);
        let w1 = self.cu(at + 1);
        let p1 = self.b.access_chain(pt, None, flag, [z, w1])?;
        self.b.store(p1, tag, None, [])?;
        let u4 = self.vec(Ty::U);
        for (k, t) in self.temps.clone().into_iter().enumerate() {
            let v = self.b.load(u4, None, t, None, [])?;
            for j in 0..4u32 {
                let x = self.b.composite_extract(tu, None, v, [j])?;
                let i = self.cu(at + 2 + 4 * k as u32 + j);
                let pw = self.b.access_chain(pt, None, flag, [z, i])?;
                self.b.store(pw, x, None, [])?;
            }
        }
        self.b.branch(done)?;
        self.b.begin_block(Some(done))?;
        Ok(())
    }

    fn bitcast(&mut self, v: Word, from: Ty, to: Ty, n: u32) -> R<Word> {
        if from == to {
            return Ok(v);
        }
        let t = self.vec_n(to, n);
        Ok(self.b.bitcast(t, None, v)?)
    }

    // ---- operand reading -------------------------------------------------

    fn index(&mut self, i: &Index) -> R<Word> {
        Ok(match i {
            Index::Imm(n) => self.cu(*n),
            Index::Rel(o) => self.scalar(o, Ty::U)?,
            Index::ImmPlusRel(n, o) => {
                let r = self.scalar(o, Ty::U)?;
                let c = self.cu(*n);
                let t = self.t_u;
                self.b.i_add(t, None, r, c)?
            }
        })
    }

    /// Index into a private or shared array of `len` entries. The array is declared one
    /// longer and a dynamic index is clamped to the spare entry: D3D leaves
    /// out-of-range access undefined, but on Vulkan it can fault the GPU.
    fn index_in(&mut self, i: &Index, len: u32) -> R<Word> {
        if let Index::Imm(n) = i {
            return Ok(self.cu((*n).min(len)));
        }
        let v = self.index(i)?;
        let l = self.cu(len);
        let tu = self.t_u;
        Ok(self.b.ext_inst(tu, None, self.glsl, GLSL_UMIN, [Op::IdRef(v), Op::IdRef(l)])?)
    }

    fn imm_index(o: &Operand, k: usize) -> R<u32> {
        match o.index.get(k) {
            Some(Index::Imm(n)) => Ok(*n),
            _ => bail("expected an immediate register index"),
        }
    }

    /// The register as a raw uvec4, before swizzle.
    fn raw(&mut self, o: &Operand) -> R<Word> {
        let u4 = self.vec(Ty::U);
        let pu4 = self.ptr(spirv::StorageClass::Private, u4);
        Ok(match o.ty {
            optype::TEMP => {
                let v = self.temps[Self::imm_index(o, 0)? as usize];
                self.b.load(u4, None, v, None, [])?
            }
            optype::INPUT if self.gs_in.is_some() && o.index.len() == 2 => {
                let (arr, len) = self.in_arr.ok_or("input read with no inputs declared")?;
                let (verts, regs) = self.gs_in.unwrap();
                let i = match (&o.index[0], &o.index[1]) {
                    (Index::Imm(v), Index::Imm(r)) => self.cu((v * regs + r).min(len)),
                    (v, r) => {
                        let v = self.index_in(v, verts - 1)?;
                        let r = self.index_in(r, regs - 1)?;
                        let tu = self.t_u;
                        let n = self.cu(regs);
                        let m = self.b.i_mul(tu, None, v, n)?;
                        self.b.i_add(tu, None, m, r)?
                    }
                };
                let p = self.b.access_chain(pu4, None, arr, [i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::INPUT => {
                let (arr, len) = self.in_arr.ok_or("input read with no inputs declared")?;
                let i = self.index_in(&o.index[o.index.len() - 1], len)?;
                let p = self.b.access_chain(pu4, None, arr, [i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::OUTPUT => {
                let (arr, len) = self.out_arr.ok_or("output read with no outputs declared")?;
                let i = self.index_in(&o.index[0], len)?;
                let p = self.b.access_chain(pu4, None, arr, [i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::INDEXABLE_TEMP => {
                let (var, len) = *self.xtemps.get(&Self::imm_index(o, 0)?).ok_or("undeclared x#")?;
                let i = self.index_in(&o.index[1], len)?;
                let p = self.b.access_chain(pu4, None, var, [i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::IMM32 => {
                let vals: Vec<u32> = if o.imm.len() == 1 { vec![o.imm[0]; 4] } else { o.imm.clone() };
                let ids: Vec<Word> = vals.iter().map(|&v| self.cu(v)).collect();
                self.b.constant_composite(u4, ids)
            }
            optype::CONSTANT_BUFFER => {
                let cb_slot = Self::imm_index(o, 0)?;
                let var = *self.cbs.get(&cb_slot).ok_or("undeclared cb#")?;
                let mut i = self.index(&o.index[1])?;
                if let Some((pslot, iid_var)) = self.instanced_prim_cb {
                    if pslot == cb_slot {
                        let (ti, tu) = (self.t_i, self.t_u);
                        let iid_i = self.b.load(ti, None, iid_var, None, [])?;
                        let iid_u = self.b.bitcast(tu, None, iid_i)?;
                        let stride = self.cu(PRIMITIVE_UB_VEC4S);
                        let base = self.b.i_mul(tu, None, iid_u, stride)?;
                        i = self.b.i_add(tu, None, base, i)?;
                    }
                }
                let zero = self.cu(0);
                let p = self.ptr(spirv::StorageClass::Uniform, u4);
                let p = self.b.access_chain(p, None, var, [zero, i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::IMM_CONSTANT_BUFFER => {
                let (var, len) = self.icb.ok_or("icb read with no icb")?;
                let i = self.index_in(&o.index[0], len)?;
                let p = self.b.access_chain(pu4, None, var, [i])?;
                self.b.load(u4, None, p, None, [])?
            }
            optype::INPUT_COVERAGE_MASK => {
                let (var, ..) = *self.builtins.get(&optype::INPUT_COVERAGE_MASK).ok_or("vCoverage read without its declaration")?;
                let (ti, zero) = (self.t_i, self.cu(0));
                let p = self.ptr(spirv::StorageClass::Input, ti);
                let p = self.b.access_chain(p, None, var, [zero])?;
                let v = self.b.load(ti, None, p, None, [])?;
                let v = self.bitcast(v, Ty::I, Ty::U, 1)?;
                self.widen(v, 1)?
            }
            t if self.builtins.contains_key(&t) => {
                let (var, ty, n) = self.builtins[&t];
                let vt = self.vec_n(ty, n);
                let v = self.b.load(vt, None, var, None, [])?;
                let v = self.bitcast(v, ty, Ty::U, n)?;
                self.widen(v, n)?
            }
            t => return bail(format!("read of operand type {t}")),
        })
    }

    /// Pads an n-component uint value to uvec4 (missing components 0).
    fn widen(&mut self, v: Word, n: u32) -> R<Word> {
        let u4 = self.vec(Ty::U);
        let z = self.cu(0);
        Ok(match n {
            4 => v,
            1 => self.b.composite_construct(u4, None, [v, z, z, z])?,
            _ => {
                let zero4 = self.splat(Ty::U, 0);
                let mut idx: Vec<u32> = (0..n).collect();
                idx.extend(4 + n..8);
                let wide = self.vec_n(Ty::U, n);
                let _ = wide;
                // shuffle (v, zero4): v components first, then zeros
                self.b.vector_shuffle(u4, None, v, zero4, idx)?
            }
        })
    }

    fn swizzle_of(o: &Operand) -> [u32; 4] {
        match o.comps {
            Comps::Swizzle(s) => s.map(|c| c as u32),
            Comps::Select(c) => [c as u32; 4],
            Comps::Mask(_) | Comps::None => [0, 1, 2, 3],
            Comps::One => [0; 4],
        }
    }

    /// Source operand as a vec4 of `t`, swizzled, with its modifier applied.
    fn src(&mut self, o: &Operand, t: Ty) -> R<Word> {
        let raw = self.raw(o)?;
        let u4 = self.vec(Ty::U);
        let s = Self::swizzle_of(o);
        if self.typed_reads && o.ty == optype::CONSTANT_BUFFER {
            if let [Index::Imm(slot), Index::Imm(reg)] = o.index[..] {
                let bits = s.iter().fold(0u8, |m, &k| m | 1 << k);
                let e = self.constant_types.entry((slot, reg)).or_default();
                if t == Ty::F { e.0 |= bits } else { e.1 |= bits }
            }
        }
        let sw = if s == [0, 1, 2, 3] { raw } else { self.b.vector_shuffle(u4, None, raw, raw, s)? };
        let v = self.bitcast(sw, Ty::U, t, 4)?;
        self.modify(v, o.modifier, t)
    }

    fn modify(&mut self, v: Word, m: Modifier, t: Ty) -> R<Word> {
        if m == Modifier::None {
            return Ok(v);
        }
        let vt = self.vec(t);
        let abs = |c: &mut Self, v| -> R<Word> {
            Ok(match t {
                Ty::F => c.b.ext_inst(vt, None, c.glsl, 4, [Op::IdRef(v)])?,
                _ => c.b.ext_inst(vt, None, c.glsl, 5, [Op::IdRef(v)])?,
            })
        };
        let neg = |c: &mut Self, v| -> R<Word> {
            Ok(match t {
                Ty::F => c.b.f_negate(vt, None, v)?,
                _ => c.b.s_negate(vt, None, v)?,
            })
        };
        match m {
            Modifier::Neg => neg(self, v),
            Modifier::Abs => abs(self, v),
            Modifier::AbsNeg => {
                let a = abs(self, v)?;
                neg(self, a)
            }
            Modifier::None => Ok(v),
        }
    }

    /// First component of a source after swizzle, as a scalar.
    fn scalar(&mut self, o: &Operand, t: Ty) -> R<Word> {
        let v = self.src(o, t)?;
        let st = self.scal(t);
        Ok(self.b.composite_extract(st, None, v, [0])?)
    }

    /// First n components of a source as a vector (or scalar for n=1).
    fn src_n(&mut self, o: &Operand, t: Ty, n: u32) -> R<Word> {
        let v = self.src(o, t)?;
        if n == 4 {
            return Ok(v);
        }
        if n == 1 {
            let st = self.scal(t);
            return Ok(self.b.composite_extract(st, None, v, [0])?);
        }
        let vt = self.vec_n(t, n);
        Ok(self.b.vector_shuffle(vt, None, v, v, 0..n)?)
    }

    // ---- operand writing -------------------------------------------------

    fn mask_of(o: &Operand) -> u8 {
        match o.comps {
            Comps::Mask(m) => m,
            Comps::One => 1,
            _ => 0xf,
        }
    }

    /// Writes a vec4 of `t` to the destination, respecting its write mask.
    fn dst(&mut self, o: &Operand, v: Word, t: Ty, saturate: bool) -> R<()> {
        if o.ty == optype::NULL {
            return Ok(());
        }
        let mut v = v;
        if saturate && t == Ty::F {
            let f4 = self.vec(Ty::F);
            let z = self.splat(Ty::F, 0f32.to_bits());
            let one = self.splat(Ty::F, 1f32.to_bits());
            v = self.b.ext_inst(f4, None, self.glsl, GLSL_FCLAMP, [Op::IdRef(v), Op::IdRef(z), Op::IdRef(one)])?;
        }
        let u4 = self.vec(Ty::U);
        let v = self.bitcast(v, t, Ty::U, 4)?;
        let mask = Self::mask_of(o);
        if o.ty == optype::OUTPUT_DEPTH || o.ty == optype::OUTPUT_DEPTH_GE || o.ty == optype::OUTPUT_DEPTH_LE {
            let var = self.out_depth.ok_or("depth write without depth output")?;
            let tf = self.t_f;
            let tu = self.t_u;
            let x = self.b.composite_extract(tu, None, v, [0])?;
            let x = self.b.bitcast(tf, None, x)?;
            self.b.store(var, x, None, [])?;
            return Ok(());
        }
        if o.ty == optype::OUTPUT_COVERAGE_MASK {
            let var = self.out_mask.ok_or("oMask write without its output")?;
            let (ti, tu, zero) = (self.t_i, self.t_u, self.cu(0));
            let x = self.b.composite_extract(tu, None, v, [0])?;
            let x = self.b.bitcast(ti, None, x)?;
            let p = self.ptr(spirv::StorageClass::Output, ti);
            let p = self.b.access_chain(p, None, var, [zero])?;
            self.b.store(p, x, None, [])?;
            return Ok(());
        }
        let pu4 = self.ptr(spirv::StorageClass::Private, u4);
        let ptr = match o.ty {
            optype::TEMP => self.temps[Self::imm_index(o, 0)? as usize],
            optype::OUTPUT => {
                let (arr, len) = self.out_arr.ok_or("output write with no outputs")?;
                let i = self.index_in(&o.index[0], len)?;
                self.b.access_chain(pu4, None, arr, [i])?
            }
            optype::INDEXABLE_TEMP => {
                let (var, len) = *self.xtemps.get(&Self::imm_index(o, 0)?).ok_or("undeclared x#")?;
                let i = self.index_in(&o.index[1], len)?;
                self.b.access_chain(pu4, None, var, [i])?
            }
            t => return bail(format!("write to operand type {t}")),
        };
        let val = if mask == 0xf {
            v
        } else {
            let old = self.b.load(u4, None, ptr, None, [])?;
            let sel: Vec<u32> = (0..4).map(|i| if mask & (1 << i) != 0 { 4 + i } else { i }).collect();
            self.b.vector_shuffle(u4, None, old, v, sel)?
        };
        self.b.store(ptr, val, None, [])?;
        Ok(())
    }

    fn bool_to_mask(&mut self, b: Word) -> R<Word> {
        let all = self.splat(Ty::U, !0);
        let none = self.splat(Ty::U, 0);
        let u4 = self.vec(Ty::U);
        Ok(self.b.select(u4, None, b, all, none)?)
    }

    fn nonzero(&mut self, v: Word, scalar: bool) -> R<Word> {
        if scalar {
            let tb = self.t_bool;
            let z = self.cu(0);
            Ok(self.b.i_not_equal(tb, None, v, z)?)
        } else {
            let tb = self.v4b;
            let z = self.splat(Ty::U, 0);
            Ok(self.b.i_not_equal(tb, None, v, z)?)
        }
    }

    /// The condition of if/breakc/discard/... honoring the test-zero/nonzero bit.
    fn test(&mut self, ins: &Instr, o: &Operand) -> R<Word> {
        let v = self.scalar(o, Ty::U)?;
        let tb = self.t_bool;
        let z = self.cu(0);
        let nonzero = ins.control & (1 << 7) != 0;
        Ok(if nonzero { self.b.i_not_equal(tb, None, v, z)? } else { self.b.i_equal(tb, None, v, z)? })
    }

    fn glsl1(&mut self, t: Ty, op: u32, a: Word) -> R<Word> {
        let vt = self.vec(t);
        Ok(self.b.ext_inst(vt, None, self.glsl, op, [Op::IdRef(a)])?)
    }
    fn glsl2(&mut self, t: Ty, op: u32, a: Word, b: Word) -> R<Word> {
        let vt = self.vec(t);
        Ok(self.b.ext_inst(vt, None, self.glsl, op, [Op::IdRef(a), Op::IdRef(b)])?)
    }

    fn mask31(&mut self, v: Word) -> R<Word> {
        let m = self.splat(Ty::U, 31);
        let u4 = self.vec(Ty::U);
        Ok(self.b.bitwise_and(u4, None, v, m)?)
    }

    // ---- returns -----------------------------------------------------------

    fn epilogue(&mut self) -> R<()> {
        let u4 = self.vec(Ty::U);
        let pu4 = self.ptr(spirv::StorageClass::Private, u4);
        if let (Some((buf, vid)), Some((arr, regs))) = (self.capture, self.out_arr) {
            let ti = self.t_i;
            let tu = self.t_u;
            let v = self.b.load(ti, None, vid, None, [])?;
            let v = self.b.bitcast(tu, None, v)?;
            let n = self.cu(regs);
            let base = self.b.i_mul(tu, None, v, n)?;
            let pb = self.ptr(spirv::StorageClass::StorageBuffer, u4);
            let z = self.cu(0);
            for r in 0..regs {
                let i = self.cu(r);
                let p = self.b.access_chain(pu4, None, arr, [i])?;
                let x = self.b.load(u4, None, p, None, [])?;
                let at = self.b.i_add(tu, None, base, i)?;
                let q = self.b.access_chain(pb, None, buf, [z, at])?;
                self.b.store(q, x, None, [])?;
            }
        }
        let outs = self.epilogue.clone();
        for (reg, var, ty, comp) in outs {
            let (arr, _) = self.out_arr.unwrap();
            let i = self.cu(reg);
            let p = self.b.access_chain(pu4, None, arr, [i])?;
            let v = self.b.load(u4, None, p, None, [])?;
            let v = match comp {
                Some(k) => {
                    let tu = self.t_u;
                    let x = self.b.composite_extract(tu, None, v, [k])?;
                    self.bitcast(x, Ty::U, ty, 1)?
                }
                None => self.bitcast(v, Ty::U, ty, 4)?,
            };
            let v = if self.flip_pos == Some(var) {
                let (tf, f4) = (self.t_f, self.vec(Ty::F));
                let y = self.b.composite_extract(tf, None, v, [1])?;
                let y = self.b.f_negate(tf, None, y)?;
                self.b.composite_insert(f4, None, y, v, [1])?
            } else {
                v
            };
            self.b.store(var, v, None, [])?;
        }
        Ok(())
    }

    fn ret(&mut self) -> R<()> {
        self.ensure_block()?;
        // A geometry shader's outputs leave only through emit.
        if self.stage != 2 {
            self.epilogue()?;
        }
        self.b.ret()?;
        self.terminated = true;
        Ok(())
    }
}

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
    declare_io(&mut c, &sigs.inputs, &sigs.outputs, &ins)?;

    // Declarations come first in the stream; everything global is made before main.
    let mut body_start = 0;
    for (k, i) in ins.iter().enumerate() {
        if !decode::is_declaration(i.op) && i.op != op::CUSTOMDATA {
            body_start = k;
            break;
        }
        declare(&mut c, i, &mut early_depth)?;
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
        decorate_binding(&mut c, buf, binding(BINDING_CAPTURE, BindingKind::StorageBuffer, u32::MAX));
        let ti = c.t_i;
        let vid = builtin_var(&mut c, Input, ti, spirv::BuiltIn::VertexIndex);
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
        decorate_binding(&mut c, flag, binding(BINDING_LOOP_GUARD, BindingKind::StorageBuffer, u32::MAX));
        let pu = c.ptr(Private, tu);
        let zero = c.cu(0);
        let counter = c.b.variable(pu, None, Private, Some(zero));
        c.guard = Some((cap, flag, counter));
    }
    let fn_ty = c.b.type_function(void, []);
    let main = c.b.begin_function(void, None, spirv::FunctionControl::NONE, fn_ty)?;
    c.b.begin_block(None)?;
    prologue(&mut c)?;
    let mut k = body_start;
    while k < ins.len() {
        emit(&mut c, &ins, k)?;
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

fn decorate_binding(c: &mut Ctx, var: Word, b: Binding) {
    c.b.decorate(var, spirv::Decoration::DescriptorSet, [Op::LiteralBit32(c.set)]);
    c.b.decorate(var, spirv::Decoration::Binding, [Op::LiteralBit32(b.binding)]);
    c.bindings.push(Binding { set: c.set, ..b });
}

fn binding(binding: u32, kind: BindingKind, slot: u32) -> Binding {
    Binding { set: 0, binding, kind, slot, dim: 0, ty: Ty::U, stride: 0, size: 0, access: 0 }
}

/// One variable per built-in: SPIR-V allows a built-in to be declared only once.
fn builtin_var(c: &mut Ctx, sc: spirv::StorageClass, ty: Word, bi: spirv::BuiltIn) -> Word {
    if let Some(&v) = c.builtin_vars.get(&(bi as u32, sc as u32)) {
        return v;
    }
    let p = c.ptr(sc, ty);
    let v = c.b.variable(p, None, sc, None);
    c.b.decorate(v, spirv::Decoration::BuiltIn, [Op::BuiltIn(bi)]);
    c.interface.push(v);
    c.builtin_vars.insert((bi as u32, sc as u32), v);
    v
}

/// Input and output variables from the signatures, plus the private arrays all
/// register access goes through.
fn declare_io(c: &mut Ctx, inputs: &[Element], outputs: &[Element], ins: &[Instr]) -> R<()> {
    use spirv::StorageClass::{Input, Private};
    let u4 = c.vec(Ty::U);
    // Interpolation per input register, from dcl_input_ps.
    let mut interp: HashMap<u32, u32> = HashMap::new();
    for i in ins {
        if matches!(i.op, op::DCL_INPUT_PS | op::DCL_INPUT_PS_SIV) {
            if let Some(Index::Imm(r)) = i.operands.first().and_then(|o| o.index.first()) {
                interp.insert(*r, i.control & 0xf);
            }
        }
    }
    let in_regs = inputs.iter().filter(|e| e.register != u32::MAX).map(|e| e.register + 1).max().unwrap_or(0);
    if c.stage == 2 {
        let prim = ins.iter().find(|i| i.op == op::DCL_GS_INPUT_PRIMITIVE).map(|i| i.control & 0x3f).unwrap_or(0);
        let verts = match prim {
            1 => 1,
            2 => 2,
            3 => 3,
            6 => 4,
            7 => 6,
            p => return bail(format!("geometry input primitive {p}")),
        };
        c.gs_in = Some((verts, in_regs.max(1)));
        if in_regs == 0 {
            return declare_outputs(c, outputs, ins);
        }
        let total = verts * in_regs;
        let n = c.cu(total + 1);
        let at = c.b.type_array(u4, n);
        let p = c.ptr(Private, at);
        let arr = c.b.variable(p, None, Private, None);
        c.in_arr = Some((arr, total));
        let nv = c.cu(verts);
        let mut done = std::collections::HashSet::new();
        for e in inputs {
            if e.register == u32::MAX || !done.insert(e.register) {
                continue;
            }
            let ty = component_ty(e.component_type);
            let vt = c.vec(ty);
            let source = match e.system_value {
                sig::sv::POSITION => {
                    // gl_in[].gl_Position: an arrayed block with a builtin member.
                    let f4 = c.vec(Ty::F);
                    let sid = c.b.id();
                    let st = c.b.type_struct_id(Some(sid), [f4]);
                    c.b.decorate(st, spirv::Decoration::Block, []);
                    c.b.member_decorate(st, 0, spirv::Decoration::BuiltIn, [Op::BuiltIn(spirv::BuiltIn::Position)]);
                    let at = c.b.type_array(st, nv);
                    let p = c.ptr(Input, at);
                    let v = c.b.variable(p, None, Input, None);
                    c.interface.push(v);
                    Source::PerVertex { var: v, ty: Ty::F, block: true }
                }
                0 => {
                    let at = c.b.type_array(vt, nv);
                    let p = c.ptr(Input, at);
                    let v = c.b.variable(p, None, Input, None);
                    c.b.decorate(v, spirv::Decoration::Location, [Op::LiteralBit32(e.register)]);
                    c.interface.push(v);
                    c.user_inputs.push((e.register, ty));
                    Source::PerVertex { var: v, ty, block: false }
                }
                sv => return bail(format!("input system value {sv} in stage 2")),
            };
            c.prologue.push((e.register, source));
        }
        return declare_outputs(c, outputs, ins);
    }
    if in_regs > 0 {
        let n = c.cu(in_regs + 1);
        let at = c.b.type_array(u4, n);
        let p = c.ptr(Private, at);
        let arr = c.b.variable(p, None, Private, None);
        c.in_arr = Some((arr, in_regs));
        let mut done = std::collections::HashSet::new();
        for e in inputs {
            if !done.insert(e.register) {
                continue;
            }
            let ty = component_ty(e.component_type);
            let (var, vty, n, is_frag_pos) = match (c.stage, e.system_value) {
                (0, sig::sv::POSITION) => {
                    let f4 = c.vec(Ty::F);
                    (builtin_var(c, Input, f4, spirv::BuiltIn::FragCoord), Ty::F, 4, true)
                }
                (0, sig::sv::IS_FRONT_FACE) => {
                    let tb = c.t_bool;
                    let v = builtin_var(c, Input, tb, spirv::BuiltIn::FrontFacing);
                    c.prologue.push((e.register, Source::FrontFacing(v)));
                    continue;
                }
                (0, sig::sv::SAMPLE_INDEX) => {
                    c.b.capability(spirv::Capability::SampleRateShading);
                    let ti = c.t_i;
                    (builtin_var(c, Input, ti, spirv::BuiltIn::SampleId), Ty::I, 1, false)
                }
                (0, sig::sv::PRIMITIVE_ID) => {
                    c.b.capability(spirv::Capability::Geometry);
                    let ti = c.t_i;
                    let v = builtin_var(c, Input, ti, spirv::BuiltIn::PrimitiveId);
                    c.b.decorate(v, spirv::Decoration::Flat, []);
                    (v, Ty::I, 1, false)
                }
                (0, sig::sv::RENDER_TARGET_ARRAY_INDEX) | (0, sig::sv::VIEWPORT_ARRAY_INDEX) => {
                    c.b.capability(spirv::Capability::Geometry);
                    let ti = c.t_i;
                    let bi = if e.system_value == sig::sv::RENDER_TARGET_ARRAY_INDEX {
                        spirv::BuiltIn::Layer
                    } else {
                        c.b.capability(spirv::Capability::MultiViewport);
                        spirv::BuiltIn::ViewportIndex
                    };
                    let v = builtin_var(c, Input, ti, bi);
                    c.b.decorate(v, spirv::Decoration::Flat, []);
                    (v, Ty::I, 1, false)
                }
                (1, sig::sv::VERTEX_ID) => {
                    let ti = c.t_i;
                    (builtin_var(c, Input, ti, spirv::BuiltIn::VertexIndex), Ty::I, 1, false)
                }
                (1, sig::sv::INSTANCE_ID) => {
                    c.has_instance_id = true;
                    let ti = c.t_i;
                    let v = builtin_var(c, Input, ti, spirv::BuiltIn::InstanceIndex);
                    let base = builtin_var(c, Input, ti, spirv::BuiltIn::BaseInstance);
                    c.prologue.push((e.register, Source::InstanceId { var: v, base }));
                    continue;
                }
                (_, 0) | (_, sig::sv::TARGET) => {
                    let vt = c.vec(ty);
                    let p = c.ptr(Input, vt);
                    let v = c.b.variable(p, None, Input, None);
                    let loc = if c.stage == 1 { e.vertex_location() } else { e.register };
                    c.b.decorate(v, spirv::Decoration::Location, [Op::LiteralBit32(loc)]);
                    c.user_inputs.push((loc, ty));
                    if c.stage == 0 {
                        match interp.get(&e.register).copied().unwrap_or(2) {
                            1 => c.b.decorate(v, spirv::Decoration::Flat, []),
                            3 => c.b.decorate(v, spirv::Decoration::Centroid, []),
                            4 => c.b.decorate(v, spirv::Decoration::NoPerspective, []),
                            5 => {
                                c.b.decorate(v, spirv::Decoration::NoPerspective, []);
                                c.b.decorate(v, spirv::Decoration::Centroid, [])
                            }
                            6 => {
                                c.b.capability(spirv::Capability::SampleRateShading);
                                c.b.decorate(v, spirv::Decoration::Sample, [])
                            }
                            7 => {
                                c.b.capability(spirv::Capability::SampleRateShading);
                                c.b.decorate(v, spirv::Decoration::NoPerspective, []);
                                c.b.decorate(v, spirv::Decoration::Sample, [])
                            }
                            _ => {}
                        }
                        if ty != Ty::F {
                            c.b.decorate(v, spirv::Decoration::Flat, []);
                        }
                    }
                    c.interface.push(v);
                    (v, ty, 4, false)
                }
                (s, sv) => return bail(format!("input system value {sv} in stage {s}")),
            };
            c.prologue.push((e.register, Source::Plain { var, ty: vty, n, frag_pos: is_frag_pos }));
        }
    }

    declare_outputs(c, outputs, ins)
}

fn declare_outputs(c: &mut Ctx, outputs: &[Element], ins: &[Instr]) -> R<()> {
    use spirv::StorageClass::{Output, Private};
    let u4 = c.vec(Ty::U);
    let out_regs = outputs.iter().filter(|e| e.register != u32::MAX).map(|e| e.register + 1).max().unwrap_or(0);
    if out_regs > 0 {
        let n = c.cu(out_regs + 1);
        let at = c.b.type_array(u4, n);
        let p = c.ptr(Private, at);
        // Output components the shader never writes reach the render target as 0 on
        // D3D11 hardware (seen on NVIDIA); starting the outputs at zero matches that.
        let zero = c.b.constant_null(at);
        let arr = c.b.variable(p, None, Private, Some(zero));
        c.out_arr = Some((arr, out_regs));
        let mut done = std::collections::HashSet::new();
        for e in outputs {
            if e.register == u32::MAX || !done.insert(e.register) {
                continue;
            }
            let ty = component_ty(e.component_type);
            let vt = c.vec(ty);
            let mut comp = None;
            let var = match (c.stage, e.system_value) {
                (1 | 2, sig::sv::POSITION) => {
                    let v = builtin_var(c, Output, vt, spirv::BuiltIn::Position);
                    if c.flip_y {
                        c.flip_pos = Some(v);
                    }
                    v
                }
                (2, sig::sv::RENDER_TARGET_ARRAY_INDEX) | (2, sig::sv::VIEWPORT_ARRAY_INDEX) => {
                    let bi = if e.system_value == sig::sv::RENDER_TARGET_ARRAY_INDEX {
                        spirv::BuiltIn::Layer
                    } else {
                        c.b.capability(spirv::Capability::MultiViewport);
                        spirv::BuiltIn::ViewportIndex
                    };
                    comp = Some(e.mask.trailing_zeros());
                    let ti = c.t_i;
                    let v = builtin_var(c, Output, ti, bi);
                    c.epilogue.push((e.register, v, Ty::I, comp));
                    continue;
                }
                (_, 0) | (_, sig::sv::TARGET) => {
                    let p = c.ptr(Output, vt);
                    let v = c.b.variable(p, None, Output, None);
                    c.b.decorate(v, spirv::Decoration::Location, [Op::LiteralBit32(e.register)]);
                    c.interface.push(v);
                    c.user_outputs.push((e.register, ty));
                    v
                }
                (s, sv) => return bail(format!("output system value {sv} in stage {s}")),
            };
            c.epilogue.push((e.register, var, ty, comp));
        }
    }
    // oDepth has no register; it comes from the depth output operand.
    if outputs.iter().any(|e| e.register == u32::MAX && e.name.eq_ignore_ascii_case("SV_Depth"))
        || ins.iter().any(|i| i.operands.iter().any(|o| o.ty == optype::OUTPUT_DEPTH))
    {
        let tf = c.t_f;
        c.out_depth = Some(builtin_var(c, Output, tf, spirv::BuiltIn::FragDepth));
    }
    if ins.iter().any(|i| i.operands.iter().any(|o| o.ty == optype::OUTPUT_COVERAGE_MASK)) {
        let one = c.cu(1);
        let at = c.b.type_array(c.t_i, one);
        c.out_mask = Some(builtin_var(c, Output, at, spirv::BuiltIn::SampleMask));
    }
    Ok(())
}

/// Where one input register's value comes from, copied into the register array at
/// the start of the shader.
#[derive(Clone, Copy)]
enum Source {
    /// `n` components of type `ty` from `var`. `frag_pos` turns FragCoord.w (1/w) back into w.
    Plain { var: Word, ty: Ty, n: u32, frag_pos: bool },
    /// FrontFacing: a bool, where D3D wants ~0 / 0.
    FrontFacing(Word),
    /// InstanceIndex - BaseInstance: D3D instance ids start at 0.
    InstanceId { var: Word, base: Word },
    /// Geometry shader input: one vec4 per vertex of the primitive (`block`: the
    /// Position member of gl_in[]).
    PerVertex { var: Word, ty: Ty, block: bool },
}

fn prologue(c: &mut Ctx) -> R<()> {
    let u4 = c.vec(Ty::U);
    let pu4 = c.ptr(spirv::StorageClass::Private, u4);
    let items = c.prologue.clone();
    for (reg, source) in items {
        if let Source::PerVertex { var, ty, block } = source {
            let (verts, regs) = c.gs_in.unwrap();
            let (arr, _) = c.in_arr.unwrap();
            let vt = c.vec(ty);
            let pv = c.ptr(spirv::StorageClass::Input, vt);
            let zero = c.cu(0);
            for v in 0..verts {
                let vi = c.cu(v);
                let p = if block { c.b.access_chain(pv, None, var, [vi, zero])? } else { c.b.access_chain(pv, None, var, [vi])? };
                let x = c.b.load(vt, None, p, None, [])?;
                let x = c.bitcast(x, ty, Ty::U, 4)?;
                let at = c.cu(v * regs + reg);
                let q = c.b.access_chain(pu4, None, arr, [at])?;
                c.b.store(q, x, None, [])?;
            }
            continue;
        }
        let value = match source {
            Source::FrontFacing(var) => {
                let tb = c.t_bool;
                let f = c.b.load(tb, None, var, None, [])?;
                let all = c.cu(!0);
                let zero = c.cu(0);
                let tu = c.t_u;
                let s = c.b.select(tu, None, f, all, zero)?;
                c.widen(s, 1)?
            }
            Source::InstanceId { var, base } => {
                let ti = c.t_i;
                let a = c.b.load(ti, None, var, None, [])?;
                let bse = c.b.load(ti, None, base, None, [])?;
                let d = c.b.i_sub(ti, None, a, bse)?;
                let tu = c.t_u;
                let d = c.b.bitcast(tu, None, d)?;
                c.widen(d, 1)?
            }
            Source::PerVertex { .. } => unreachable!(),
            Source::Plain { var, ty, n, frag_pos } => {
                let vt = c.vec_n(ty, n);
                let mut v = c.b.load(vt, None, var, None, [])?;
                if frag_pos {
                    // Vulkan FragCoord.w is 1/w; D3D wants w.
                    let tf = c.t_f;
                    let w = c.b.composite_extract(tf, None, v, [3])?;
                    let one = c.cf(1.0);
                    let rw = c.b.f_div(tf, None, one, w)?;
                    let f4 = c.vec(Ty::F);
                    v = c.b.composite_insert(f4, None, rw, v, [3])?;
                }
                let v = c.bitcast(v, ty, Ty::U, n)?;
                c.widen(v, n)?
            }
        };
        let (arr, _) = c.in_arr.unwrap();
        let i = c.cu(reg);
        let p = c.b.access_chain(pu4, None, arr, [i])?;
        c.b.store(p, value, None, [])?;
    }
    Ok(())
}

fn declare(c: &mut Ctx, i: &Instr, early_depth: &mut bool) -> R<()> {
    use spirv::StorageClass::*;
    let u4 = c.vec(Ty::U);
    match i.op {
        op::DCL_GLOBAL_FLAGS => *early_depth = i.raw.is_empty() && (i.control >> 2) & 1 != 0,
        op::DCL_TEMPS => {
            let n = i.raw.first().copied().unwrap_or(0);
            let p = c.ptr(Private, u4);
            for _ in 0..n {
                let v = c.b.variable(p, None, Private, None);
                c.temps.push(v);
            }
        }
        op::DCL_INDEXABLE_TEMP => {
            let (reg, len) = (i.raw[0], i.raw[1]);
            let n = c.cu(len + 1);
            let at = c.b.type_array(u4, n);
            let p = c.ptr(Private, at);
            let v = c.b.variable(p, None, Private, None);
            c.xtemps.insert(reg, (v, len));
        }
        op::DCL_CONSTANT_BUFFER => {
            let o = &i.operands[0];
            let slot = Ctx::imm_index(o, 0)?;
            let size = Ctx::imm_index(o, 1)?.max(1);
            // A dynamically indexed buffer is declared at D3D's 4096-register maximum:
            // past the declared size D3D reads 0 from the bound range, while indexing
            // past a SPIR-V array's length is undefined (NVIDIA clamps to the last
            // element). Robust buffer access then gives D3D's zeros.
            let dynamic = i.control & 1 != 0;
            let widen_prim = c.stage == 1
                && c.instance_primitive_ub
                && !c.has_instance_id
                && size <= PRIMITIVE_UB_VEC4S
                && (slot >= 32 || (c.exclude_cb_mask & (1u32 << slot)) == 0)
                && c.instanced_prim_cb.is_none();
            let len = if widen_prim {
                PRIMITIVE_UB_VEC4S * MAX_INSTANCES_PER_BATCH
            } else if dynamic {
                4096
            } else {
                size
            };
            let n = c.cu(len);
            if widen_prim {
                let ti = c.t_i;
                let iid = builtin_var(c, spirv::StorageClass::Input, ti, spirv::BuiltIn::InstanceIndex);
                c.instanced_prim_cb = Some((slot, iid));
            }
            // Its own array type: the builder merges identical types, and the stride
            // would then also land on a same-length Private array (registers), which is
            // invalid SPIR-V that crashes NVIDIA's pipeline compiler.
            let aid = c.b.id();
            let at = c.b.type_array_id(Some(aid), u4, n);
            c.b.decorate(at, spirv::Decoration::ArrayStride, [Op::LiteralBit32(16)]);
            // A struct per buffer: identical structs would be merged by the builder.
            let sid = c.b.id();
            let st = c.b.type_struct_id(Some(sid), [at]);
            c.b.decorate(st, spirv::Decoration::Block, []);
            c.b.member_decorate(st, 0, spirv::Decoration::Offset, [Op::LiteralBit32(0)]);
            let p = c.ptr(Uniform, st);
            let v = c.b.variable(p, None, Uniform, None);
            decorate_binding(c, v, Binding { size, ..binding(slot, BindingKind::UniformBuffer, slot) });
            c.cbs.insert(slot, v);
        }
        op::DCL_SAMPLER => {
            let slot = Ctx::imm_index(&i.operands[0], 0)?;
            let st = c.b.type_sampler();
            let p = c.ptr(UniformConstant, st);
            let v = c.b.variable(p, None, UniformConstant, None);
            // dim carries the sampler mode: 1 = comparison
            decorate_binding(c, v, Binding { dim: i.control & 3, ..binding(BINDING_SAMPLER + slot, BindingKind::Sampler, slot) });
            c.samplers.insert(slot, v);
        }
        op::DCL_RESOURCE | op::DCL_UAV_TYPED => {
            let uav = i.op == op::DCL_UAV_TYPED;
            let slot = Ctx::imm_index(&i.operands[0], 0)?;
            let d = i.control & 0x1f;
            let (dim, coords, arrayed, ms, is_buffer) = dim_info(d)?;
            let sampled = return_ty(i.raw[0]);
            let st = c.scal(sampled);
            let img_ty = c.b.type_image(
                st,
                dim,
                0,
                arrayed as u32,
                ms as u32,
                if uav { 2 } else { 1 },
                spirv::ImageFormat::Unknown,
                None,
            );
            let p = c.ptr(UniformConstant, img_ty);
            let v = c.b.variable(p, None, UniformConstant, None);
            let (bnum, kind) = match (uav, is_buffer) {
                (false, false) => (BINDING_TEXTURE + slot, BindingKind::SampledImage),
                (false, true) => (BINDING_TEXTURE + slot, BindingKind::UniformTexelBuffer),
                (true, false) => (BINDING_UAV + slot, BindingKind::StorageImage),
                (true, true) => (BINDING_UAV + slot, BindingKind::StorageTexelBuffer),
            };
            decorate_binding(c, v, Binding { dim: d, ty: sampled, ..binding(bnum, kind, slot) });
            let tex = Tex { var: v, img_ty, sampled, dim: d, coords, is_buffer, ms, arrayed };
            if uav {
                c.mems.insert((optype::UAV, slot), Mem::Image(tex));
            } else {
                c.texs.insert(slot, tex);
            }
        }
        op::DCL_RESOURCE_RAW | op::DCL_RESOURCE_STRUCTURED | op::DCL_UAV_RAW | op::DCL_UAV_STRUCTURED => {
            let uav = matches!(i.op, op::DCL_UAV_RAW | op::DCL_UAV_STRUCTURED);
            let slot = Ctx::imm_index(&i.operands[0], 0)?;
            let stride = if matches!(i.op, op::DCL_RESOURCE_STRUCTURED | op::DCL_UAV_STRUCTURED) { i.raw[0] } else { 0 };
            let tu = c.t_u;
            let ra = c.b.type_runtime_array(tu);
            c.b.decorate(ra, spirv::Decoration::ArrayStride, [Op::LiteralBit32(4)]);
            let sid = c.b.id();
            let st = c.b.type_struct_id(Some(sid), [ra]);
            c.b.decorate(st, spirv::Decoration::Block, []);
            c.b.member_decorate(st, 0, spirv::Decoration::Offset, [Op::LiteralBit32(0)]);
            if !uav {
                c.b.member_decorate(st, 0, spirv::Decoration::NonWritable, []);
            }
            let p = c.ptr(StorageBuffer, st);
            let v = c.b.variable(p, None, StorageBuffer, None);
            let bnum = if uav { BINDING_UAV + slot } else { BINDING_TEXTURE + slot };
            decorate_binding(c, v, Binding { stride, ..binding(bnum, BindingKind::StorageBuffer, slot) });
            let ptr_ty = c.ptr(StorageBuffer, tu);
            let key = (if uav { optype::UAV } else { optype::RESOURCE }, slot);
            c.mems.insert(key, Mem::Words { var: v, ptr_ty, stride, in_struct: true, len: 0 });
        }
        op::DCL_TGSM_RAW | op::DCL_TGSM_STRUCTURED => {
            let slot = Ctx::imm_index(&i.operands[0], 0)?;
            let (stride, words) = if i.op == op::DCL_TGSM_RAW {
                (0, i.raw[0] / 4)
            } else {
                (i.raw[0], i.raw[0] * i.raw[1] / 4)
            };
            let tu = c.t_u;
            let n = c.cu(words + 1);
            let at = c.b.type_array(tu, n);
            let p = c.ptr(Workgroup, at);
            let v = c.b.variable(p, None, Workgroup, None);
            let ptr_ty = c.ptr(Workgroup, tu);
            c.mems.insert((optype::TGSM, slot), Mem::Words { var: v, ptr_ty, stride, in_struct: false, len: words });
        }
        op::DCL_THREAD_GROUP => c.thread_group = [i.raw[0], i.raw[1], i.raw[2]],
        op::DCL_INPUT | op::DCL_INPUT_SGV | op::DCL_INPUT_SIV => {
            let o = &i.operands[0];
            let (bi, ty, n) = match o.ty {
                optype::THREAD_ID => (spirv::BuiltIn::GlobalInvocationId, Ty::U, 3),
                optype::THREAD_GROUP_ID => (spirv::BuiltIn::WorkgroupId, Ty::U, 3),
                optype::THREAD_ID_IN_GROUP => (spirv::BuiltIn::LocalInvocationId, Ty::U, 3),
                optype::THREAD_ID_IN_GROUP_FLAT => (spirv::BuiltIn::LocalInvocationIndex, Ty::U, 1),
                optype::INPUT_COVERAGE_MASK => {
                    // vCoverage: SPIR-V's SampleMask input is an int[1], read through
                    // element 0 (see the operand read).
                    if !c.builtins.contains_key(&o.ty) {
                        let one = c.cu(1);
                        let at = c.b.type_array(c.t_i, one);
                        let v = builtin_var(c, Input, at, spirv::BuiltIn::SampleMask);
                        c.builtins.insert(o.ty, (v, Ty::I, 1));
                    }
                    return Ok(());
                }
                optype::INPUT_PRIMITIVEID | optype::INPUT_GS_INSTANCE_ID => {
                    return bail(format!("input operand type {}", o.ty));
                }
                _ => return Ok(()),
            };
            if !c.builtins.contains_key(&o.ty) {
                let vt = c.vec_n(ty, n);
                let v = builtin_var(c, Input, vt, bi);
                c.builtins.insert(o.ty, (v, ty, n));
            }
        }
        op::CUSTOMDATA if i.control == 3 => {
            // Immediate constant buffer: uvec4 entries.
            let n = (i.raw.len() / 4) as u32;
            let mut ids: Vec<Word> = i
                .raw
                .chunks(4)
                .map(|w| {
                    let comps: Vec<Word> = (0..4).map(|k| c.cu(*w.get(k).unwrap_or(&0))).collect();
                    c.b.constant_composite(u4, comps)
                })
                .collect();
            let zero = c.splat(Ty::U, 0);
            ids.push(zero);
            let nn = c.cu(n + 1);
            let at = c.b.type_array(u4, nn);
            let init = c.b.constant_composite(at, ids);
            let p = c.ptr(Private, at);
            let v = c.b.variable(p, None, Private, Some(init));
            c.icb = Some((v, n));
        }
        _ => {}
    }
    Ok(())
}

/// Looks ahead from a `switch` to collect its case values, so OpSwitch can be emitted
/// with all its targets. Consecutive labels share one block.
fn switch_cases(ins: &[Instr], start: usize) -> R<(Vec<(Option<u32>, usize)>, usize)> {
    let mut depth = 0;
    let mut cases = vec![];
    let mut block = 0;
    let mut prev_was_label = false;
    for k in start + 1..ins.len() {
        let i = &ins[k];
        match i.op {
            76 => depth += 1,
            23 if depth > 0 => depth -= 1,
            23 => return Ok((cases, block + 1)),
            6 | 10 if depth == 0 => {
                if !prev_was_label && !cases.is_empty() {
                    block += 1;
                }
                let v = if i.op == 6 { Some(i.operands[0].imm[0]) } else { None };
                cases.push((v, block));
                prev_was_label = true;
                continue;
            }
            _ => {}
        }
        prev_was_label = false;
    }
    bail("switch without endswitch")
}

fn emit(c: &mut Ctx, ins: &[Instr], k: usize) -> R<()> {
    let i = &ins[k];
    let o = &i.operands;
    let sat = i.saturate;
    let (f4, i4, u4) = (c.vec(Ty::F), c.vec(Ty::I), c.vec(Ty::U));
    // control flow first: these manage blocks themselves
    match i.op {
        31 => {
            // if
            c.ensure_block()?;
            let cond = c.test(i, &o[0])?;
            let (then_l, else_l, merge) = (c.b.id(), c.b.id(), c.b.id());
            c.b.selection_merge(merge, spirv::SelectionControl::NONE)?;
            c.b.branch_conditional(cond, then_l, else_l, [])?;
            c.b.begin_block(Some(then_l))?;
            c.terminated = false;
            c.cf.push(Cf::If { merge, else_label: else_l, has_else: false });
            return Ok(());
        }
        18 => {
            // else
            let Some(Cf::If { merge, else_label, has_else }) = c.cf.last_mut() else { return bail("else outside if") };
            let (m, e) = (*merge, *else_label);
            *has_else = true;
            c.branch(m)?;
            c.b.begin_block(Some(e))?;
            c.terminated = false;
            return Ok(());
        }
        21 => {
            // endif
            let Some(Cf::If { merge, else_label, has_else }) = c.cf.pop() else { return bail("endif outside if") };
            c.branch(merge)?;
            if !has_else {
                c.b.begin_block(Some(else_label))?;
                c.terminated = false;
                c.branch(merge)?;
            }
            c.b.begin_block(Some(merge))?;
            c.terminated = false;
            return Ok(());
        }
        48 => {
            // loop
            let (header, body, cont, merge) = (c.b.id(), c.b.id(), c.b.id(), c.b.id());
            let counter = c.guard;
            c.loops += 1;
            c.label(header)?;
            c.b.loop_merge(merge, cont, spirv::LoopControl::NONE, [])?;
            c.b.branch(body)?;
            c.b.begin_block(Some(body))?;
            c.terminated = false;
            if let Some((cap, flag, v)) = counter {
                let tu = c.t_u;
                let n = c.b.load(tu, None, v, None, [])?;
                let one = c.cu(1);
                let n = c.b.i_add(tu, None, n, one)?;
                c.b.store(v, n, None, [])?;
                let capc = c.cu(cap);
                let tb = c.t_bool;
                let over = c.b.u_greater_than(tb, None, n, capc)?;
                let (stop, go) = (c.b.id(), c.b.id());
                c.b.selection_merge(go, spirv::SelectionControl::NONE)?;
                c.b.branch_conditional(over, stop, go, [])?;
                c.b.begin_block(Some(stop))?;
                let z = c.cu(0);
                let pt = c.ptr(spirv::StorageClass::StorageBuffer, tu);
                let p = c.b.access_chain(pt, None, flag, [z, z])?;
                let scope = c.cu(spirv::Scope::Device as u32);
                let sem = c.cu(0);
                c.b.atomic_i_add(tu, None, p, scope, sem, one)?;
                // The first invocation to hit the guard records which loop it was in and
                // its registers (word 1: loop number, then r0.xyzw, r1.xyzw, ...).
                let id = c.loops;
                c.record(1, id)?;
                c.b.branch(merge)?;
                c.b.begin_block(Some(go))?;
            }
            c.cf.push(Cf::Loop { header, cont, merge });
            return Ok(());
        }
        22 => {
            // endloop
            let Some(Cf::Loop { header, cont, merge }) = c.cf.pop() else { return bail("endloop outside loop") };
            c.label(cont)?;
            c.b.branch(header)?;
            c.b.begin_block(Some(merge))?;
            c.terminated = false;
            return Ok(());
        }
        2 | 3 | 7 | 8 => {
            // break, breakc, continue, continuec
            let is_break = i.op <= 3;
            let target = c
                .cf
                .iter()
                .rev()
                .find_map(|f| match f {
                    Cf::Loop { merge, cont, .. } => Some(if is_break { *merge } else { *cont }),
                    Cf::Switch { merge, .. } if is_break => Some(*merge),
                    _ => None,
                })
                .ok_or("break/continue outside loop")?;
            c.ensure_block()?;
            if i.op == 3 || i.op == 8 {
                let cond = c.test(i, &o[0])?;
                let (jump, next) = (c.b.id(), c.b.id());
                c.b.selection_merge(next, spirv::SelectionControl::NONE)?;
                c.b.branch_conditional(cond, jump, next, [])?;
                c.b.begin_block(Some(jump))?;
                c.b.branch(target)?;
                c.b.begin_block(Some(next))?;
                c.terminated = false;
            } else {
                c.b.branch(target)?;
                c.terminated = true;
            }
            return Ok(());
        }
        76 => {
            // switch
            c.ensure_block()?;
            let sel = c.scalar(&o[0], Ty::U)?;
            let (cases, blocks) = switch_cases(ins, k)?;
            let labels: Vec<Word> = (0..blocks).map(|_| c.b.id()).collect();
            let merge = c.b.id();
            let default = cases.iter().find(|(v, _)| v.is_none()).map(|(_, b)| labels[*b]).unwrap_or(merge);
            let targets: Vec<(Op, Word)> =
                cases.iter().filter_map(|(v, b)| v.map(|v| (Op::LiteralBit32(v), labels[*b]))).collect();
            c.b.selection_merge(merge, spirv::SelectionControl::NONE)?;
            c.b.switch(sel, default, targets)?;
            c.terminated = true;
            c.cf.push(Cf::Switch { merge, labels, next: 0 });
            return Ok(());
        }
        6 | 10 => {
            // case / default: consecutive labels share a block
            let prev_label = k > 0 && matches!(ins[k - 1].op, 6 | 10);
            if prev_label {
                return Ok(());
            }
            let Some(Cf::Switch { labels, next, .. }) = c.cf.last_mut() else { return bail("case outside switch") };
            let l = labels[*next];
            *next += 1;
            c.label(l)?;
            return Ok(());
        }
        23 => {
            let Some(Cf::Switch { merge, .. }) = c.cf.pop() else { return bail("endswitch outside switch") };
            c.label(merge)?;
            return Ok(());
        }
        62 => {
            return c.ret();
        }
        63 | 13 => {
            // retc, discard
            c.ensure_block()?;
            let cond = c.test(i, &o[0])?;
            let (jump, next) = (c.b.id(), c.b.id());
            c.b.selection_merge(next, spirv::SelectionControl::NONE)?;
            c.b.branch_conditional(cond, jump, next, [])?;
            c.b.begin_block(Some(jump))?;
            if i.op == 63 {
                c.epilogue()?;
                c.b.ret()?;
            } else {
                c.b.kill()?;
            }
            c.b.begin_block(Some(next))?;
            c.terminated = false;
            return Ok(());
        }
        op::CUSTOMDATA | 58 => return Ok(()),
        _ => {}
    }
    c.ensure_block()?;
    let glsl = c.glsl;
    macro_rules! f2 {
        ($m:ident) => {{
            let a = c.src(&o[1], Ty::F)?;
            let bb = c.src(&o[2], Ty::F)?;
            let r = c.b.$m(f4, None, a, bb)?;
            c.dst(&o[0], r, Ty::F, sat)?
        }};
    }
    macro_rules! i2 {
        ($m:ident, $t:expr) => {{
            let a = c.src(&o[1], $t)?;
            let bb = c.src(&o[2], $t)?;
            let vt = c.vec($t);
            let r = c.b.$m(vt, None, a, bb)?;
            c.dst(&o[0], r, $t, false)?
        }};
    }
    macro_rules! cmp {
        ($m:ident, $t:expr) => {{
            let mut a = c.src(&o[1], $t)?;
            let mut bb = c.src(&o[2], $t)?;
            if $t == Ty::F {
                a = c.flush(a)?;
                bb = c.flush(bb)?;
            }
            let r = c.b.$m(c.v4b, None, a, bb)?;
            let r = c.bool_to_mask(r)?;
            c.dst(&o[0], r, Ty::U, false)?
        }};
    }
    macro_rules! f1 {
        ($op:expr) => {{
            let a = c.src(&o[1], Ty::F)?;
            let r = c.glsl1(Ty::F, $op, a)?;
            c.dst(&o[0], r, Ty::F, sat)?
        }};
    }
    match i.op {
        0 => f2!(f_add),
        56 => f2!(f_mul),
        14 => f2!(f_div),
        50 => {
            let a = c.src(&o[1], Ty::F)?;
            let bb = c.src(&o[2], Ty::F)?;
            let d = c.src(&o[3], Ty::F)?;
            // NVIDIA's D3D11 compiler fuses mad (one rounding); separate mul and add
            // round twice and differ in the last bits.
            let r = c.b.ext_inst(f4, None, c.glsl, 50, [Op::IdRef(a), Op::IdRef(bb), Op::IdRef(d)])?;
            c.dst(&o[0], r, Ty::F, sat)?
        }
        51 | 52 => {
            let a = c.src(&o[1], Ty::F)?;
            let bb = c.src(&o[2], Ty::F)?;
            let r = c.glsl2(Ty::F, if i.op == 51 { GLSL_NMIN } else { GLSL_NMAX }, a, bb)?;
            c.dst(&o[0], r, Ty::F, sat)?
        }
        54 => {
            // mov: bit-exact unless a modifier or saturate needs float math
            if sat || o[1].modifier != Modifier::None {
                let a = c.src(&o[1], Ty::F)?;
                c.dst(&o[0], a, Ty::F, sat)?
            } else {
                c.typed_reads = false;
                let a = c.src(&o[1], Ty::U)?;
                c.typed_reads = true;
                c.dst(&o[0], a, Ty::U, false)?
            }
        }
        55 => {
            let cnd = c.src(&o[1], Ty::U)?;
            let cnd = c.nonzero(cnd, false)?;
            // Source modifiers on movc are float abs/neg: as integer ops they would turn
            // -5.0's bits into 0.875's.
            let float = sat || o[2].modifier != Modifier::None || o[3].modifier != Modifier::None;
            let (a, bb) = if float {
                (c.src(&o[2], Ty::F)?, c.src(&o[3], Ty::F)?)
            } else {
                c.typed_reads = false;
                let x = (c.src(&o[2], Ty::U)?, c.src(&o[3], Ty::U)?);
                c.typed_reads = true;
                x
            };
            let t = if float { Ty::F } else { Ty::U };
            let vt = c.vec(t);
            let r = c.b.select(vt, None, cnd, a, bb)?;
            c.dst(&o[0], r, t, sat)?
        }
        15 | 16 | 17 => {
            let n = (i.op - 13) as u32;
            let a = c.src_n(&o[1], Ty::F, n)?;
            let bb = c.src_n(&o[2], Ty::F, n)?;
            let tf = c.t_f;
            // NVIDIA's D3D11 driver runs dp2/dp3/dp4 as a multiply then a chain of fused
            // multiply-adds; OpDot rounds differently, which hash-style noise shaders
            // (frc of large dot products) turn into visibly different values.
            let d = {
                let mut acc = None;
                for k in 0..n {
                    let (x, y) = if n == 1 { (a, bb) } else { (c.b.composite_extract(tf, None, a, [k])?, c.b.composite_extract(tf, None, bb, [k])?) };
                    acc = Some(match acc {
                        None => c.b.f_mul(tf, None, x, y)?,
                        Some(s) => c.b.ext_inst(tf, None, c.glsl, 50, [Op::IdRef(x), Op::IdRef(y), Op::IdRef(s)])?,
                    });
                }
                acc.unwrap()
            };
            let r = c.b.composite_construct(f4, None, [d, d, d, d])?;
            c.dst(&o[0], r, Ty::F, sat)?
        }
        75 => f1!(GLSL_SQRT),
        68 => f1!(GLSL_INVERSE_SQRT),
        25 => f1!(GLSL_EXP2),
        47 => f1!(GLSL_LOG2),
        26 => f1!(GLSL_FRACT),
        64 => f1!(GLSL_ROUND_EVEN),
        65 => f1!(GLSL_FLOOR),
        66 => f1!(GLSL_CEIL),
        67 => f1!(GLSL_TRUNC),
        129 => {
            let a = c.src(&o[1], Ty::F)?;
            let one = c.splat(Ty::F, 1f32.to_bits());
            let r = c.b.f_div(f4, None, one, a)?;
            c.dst(&o[0], r, Ty::F, sat)?
        }
        77 => {
            let a = c.src(&o[2], Ty::F)?;
            if o[0].ty != optype::NULL {
                let s = c.glsl1(Ty::F, GLSL_SIN, a)?;
                c.dst(&o[0], s, Ty::F, sat)?;
            }
            if o[1].ty != optype::NULL {
                let co = c.glsl1(Ty::F, GLSL_COS, a)?;
                c.dst(&o[1], co, Ty::F, sat)?;
            }
        }
        11 | 12 | 122 | 123 | 124 | 125 => {
            let a = c.src(&o[1], Ty::F)?;
            let r = match i.op {
                11 => c.b.d_pdx(f4, None, a)?,
                12 => c.b.d_pdy(f4, None, a)?,
                122 => c.b.d_pdx_coarse(f4, None, a)?,
                123 => c.b.d_pdx_fine(f4, None, a)?,
                124 => c.b.d_pdy_coarse(f4, None, a)?,
                _ => c.b.d_pdy_fine(f4, None, a)?,
            };
            c.dst(&o[0], r, Ty::F, sat)?
        }
        24 => cmp!(f_ord_equal, Ty::F),
        57 => cmp!(f_unord_not_equal, Ty::F),
        49 => cmp!(f_ord_less_than, Ty::F),
        29 => cmp!(f_ord_greater_than_equal, Ty::F),
        32 => cmp!(i_equal, Ty::I),
        39 => cmp!(i_not_equal, Ty::I),
        34 => cmp!(s_less_than, Ty::I),
        33 => cmp!(s_greater_than_equal, Ty::I),
        79 => cmp!(u_less_than, Ty::U),
        80 => cmp!(u_greater_than_equal, Ty::U),
        30 => i2!(i_add, Ty::I),
        1 => i2!(bitwise_and, Ty::U),
        60 => i2!(bitwise_or, Ty::U),
        87 => i2!(bitwise_xor, Ty::U),
        59 => {
            let a = c.src(&o[1], Ty::U)?;
            let r = c.b.not(u4, None, a)?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        40 => {
            let a = c.src(&o[1], Ty::I)?;
            let r = c.b.s_negate(i4, None, a)?;
            c.dst(&o[0], r, Ty::I, false)?
        }
        35 | 82 => {
            let t = if i.op == 35 { Ty::I } else { Ty::U };
            let vt = c.vec(t);
            let a = c.src(&o[1], t)?;
            let bb = c.src(&o[2], t)?;
            let d = c.src(&o[3], t)?;
            let m = c.b.i_mul(vt, None, a, bb)?;
            let r = c.b.i_add(vt, None, m, d)?;
            c.dst(&o[0], r, t, false)?
        }
        36 | 37 | 83 | 84 => {
            let t = if i.op <= 37 { Ty::I } else { Ty::U };
            let a = c.src(&o[1], t)?;
            let bb = c.src(&o[2], t)?;
            let g = match i.op {
                36 => GLSL_SMAX,
                37 => GLSL_SMIN,
                83 => GLSL_UMAX,
                _ => GLSL_UMIN,
            };
            let r = c.glsl2(t, g, a, bb)?;
            c.dst(&o[0], r, t, false)?
        }
        38 | 81 => {
            // imul/umul: dest hi, dest lo
            let t = if i.op == 38 { Ty::I } else { Ty::U };
            let vt = c.vec(t);
            let a = c.src(&o[2], t)?;
            let bb = c.src(&o[3], t)?;
            if o[1].ty != optype::NULL {
                let lo = c.b.i_mul(vt, None, a, bb)?;
                c.dst(&o[1], lo, t, false)?;
            }
            if o[0].ty != optype::NULL {
                let st = c.b.type_struct([vt, vt]);
                let both = if t == Ty::I { c.b.s_mul_extended(st, None, a, bb)? } else { c.b.u_mul_extended(st, None, a, bb)? };
                let hi = c.b.composite_extract(vt, None, both, [1])?;
                c.dst(&o[0], hi, t, false)?;
            }
        }
        78 => {
            let a = c.src(&o[2], Ty::U)?;
            let bb = c.src(&o[3], Ty::U)?;
            if o[0].ty != optype::NULL {
                let q = c.b.u_div(u4, None, a, bb)?;
                c.dst(&o[0], q, Ty::U, false)?;
            }
            if o[1].ty != optype::NULL {
                let r = c.b.u_mod(u4, None, a, bb)?;
                c.dst(&o[1], r, Ty::U, false)?;
            }
        }
        41 | 42 | 85 => {
            let t = if i.op == 42 { Ty::I } else { Ty::U };
            let vt = c.vec(t);
            let a = c.src(&o[1], t)?;
            let s = c.src(&o[2], Ty::U)?;
            let s = c.mask31(s)?;
            let r = match i.op {
                41 => c.b.shift_left_logical(vt, None, a, s)?,
                42 => c.b.shift_right_arithmetic(vt, None, a, s)?,
                _ => c.b.shift_right_logical(vt, None, a, s)?,
            };
            c.dst(&o[0], r, t, false)?
        }
        27 | 28 | 43 | 86 => {
            let (from, to) = match i.op {
                27 => (Ty::F, Ty::I),
                28 => (Ty::F, Ty::U),
                43 => (Ty::I, Ty::F),
                _ => (Ty::U, Ty::F),
            };
            let a = c.src(&o[1], from)?;
            let vt = c.vec(to);
            // D3D's ftoi/ftou saturate (NaN gives 0, out of range gives the nearest end);
            // SPIR-V leaves out-of-range conversions undefined and NVIDIA wraps them, so a
            // negative float turns into a huge loop bound.
            let saturate = |c: &mut Ctx, lo: f32, hi: f32, top: f32, max: u32| -> R<Word> {
                let (lo, hi, top) = (c.splat(Ty::F, lo.to_bits()), c.splat(Ty::F, hi.to_bits()), c.splat(Ty::F, top.to_bits()));
                let f4 = c.vec(Ty::F);
                let x = c.b.ext_inst(f4, None, c.glsl, GLSL_NCLAMP, [Op::IdRef(a), Op::IdRef(lo), Op::IdRef(hi)])?;
                let r = if i.op == 27 { c.b.convert_f_to_s(vt, None, x)? } else { c.b.convert_f_to_u(vt, None, x)? };
                let big = c.b.f_ord_greater_than_equal(c.v4b, None, a, top)?;
                let m = c.splat(to, max);
                Ok(c.b.select(vt, None, big, m, r)?)
            };
            let r = match i.op {
                27 => saturate(c, -2147483648.0, 2147483520.0, 2147483648.0, i32::MAX as u32)?,
                28 => saturate(c, 0.0, 4294967040.0, 4294967296.0, u32::MAX)?,
                43 => c.b.convert_s_to_f(vt, None, a)?,
                _ => c.b.convert_u_to_f(vt, None, a)?,
            };
            c.dst(&o[0], r, to, sat && to == Ty::F)?
        }
        130 | 131 => {
            // f32tof16 / f16tof32, per component
            let tu = c.t_u;
            let tf = c.t_f;
            let v2 = c.b.type_vector(tf, 2);
            let a = c.src(&o[1], if i.op == 130 { Ty::F } else { Ty::U })?;
            let mut parts = vec![];
            for k in 0..4 {
                if i.op == 130 {
                    let x = c.b.composite_extract(tf, None, a, [k])?;
                    let z = c.cf(0.0);
                    let p = c.b.composite_construct(v2, None, [x, z])?;
                    parts.push(c.b.ext_inst(tu, None, glsl, GLSL_PACK_HALF_2X16, [Op::IdRef(p)])?);
                } else {
                    let x = c.b.composite_extract(tu, None, a, [k])?;
                    let p = c.b.ext_inst(v2, None, glsl, GLSL_UNPACK_HALF_2X16, [Op::IdRef(x)])?;
                    let f = c.b.composite_extract(tf, None, p, [0])?;
                    parts.push(c.b.bitcast(tu, None, f)?);
                }
            }
            let r = c.b.composite_construct(u4, None, parts)?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        138 | 139 => {
            // ubfe/ibfe dest, width, offset, value (D3D rules: width/offset & 31)
            let t = if i.op == 138 { Ty::U } else { Ty::I };
            let vt = c.vec(t);
            let w = c.src(&o[1], Ty::U)?;
            let w = c.mask31(w)?;
            let off = c.src(&o[2], Ty::U)?;
            let off = c.mask31(off)?;
            let v = c.src(&o[3], t)?;
            let mut parts = vec![];
            let st = c.scal(t);
            let tu = c.t_u;
            for k in 0..4 {
                let vk = c.b.composite_extract(st, None, v, [k])?;
                let ok = c.b.composite_extract(tu, None, off, [k])?;
                let wk = c.b.composite_extract(tu, None, w, [k])?;
                parts.push(if t == Ty::U {
                    c.b.bit_field_u_extract(st, None, vk, ok, wk)?
                } else {
                    c.b.bit_field_s_extract(st, None, vk, ok, wk)?
                });
            }
            let r = c.b.composite_construct(vt, None, parts)?;
            c.dst(&o[0], r, t, false)?
        }
        140 => {
            // bfi dest, width, offset, insert, base
            let w = c.src(&o[1], Ty::U)?;
            let w = c.mask31(w)?;
            let off = c.src(&o[2], Ty::U)?;
            let off = c.mask31(off)?;
            let ins_v = c.src(&o[3], Ty::U)?;
            let base = c.src(&o[4], Ty::U)?;
            let tu = c.t_u;
            let mut parts = vec![];
            for k in 0..4 {
                let bk = c.b.composite_extract(tu, None, base, [k])?;
                let ik = c.b.composite_extract(tu, None, ins_v, [k])?;
                let ok = c.b.composite_extract(tu, None, off, [k])?;
                let wk = c.b.composite_extract(tu, None, w, [k])?;
                parts.push(c.b.bit_field_insert(tu, None, bk, ik, ok, wk)?);
            }
            let r = c.b.composite_construct(u4, None, parts)?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        141 => {
            let a = c.src(&o[1], Ty::U)?;
            let r = c.b.bit_reverse(u4, None, a)?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        134 => {
            let a = c.src(&o[1], Ty::U)?;
            let r = c.b.bit_count(u4, None, a)?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        69..=74 | 109 | 45 | 46 | 61 => texture_op(c, i)?,
        110 | 111 => sample_info_op(c, i)?,
        163..=168 => memory_op(c, i)?,
        178 | 179 => {
            // imm_atomic_alloc / consume: D3D's hidden append counter. Unreal's Vulkan
            // RHI has no UAV counters (FVulkanUnorderedAccessView holds none), so there
            // is nothing to count with; answer "no room" (all ones), an index past any
            // buffer, so the shader's store or load at it is out of bounds and dropped
            // (robust buffer access, as D3D11 drops them). ARK's only use is the light
            // propagation volume's light list, which then stays empty.
            note_uav(c, &o[1], ACCESS_ATOMIC);
            let full = c.cu(u32::MAX);
            let r = c.b.composite_construct(u4, None, [full, full, full, full])?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        169..=189 => atomic_op(c, i)?,
        190 => {
            // sync: bit0 threads in group, bit1 shared memory, bit2 UAV group, bit3 UAV global
            let flags = i.control & 0xf;
            let mut sem = spirv::MemorySemantics::ACQUIRE_RELEASE;
            if flags & 2 != 0 {
                sem |= spirv::MemorySemantics::WORKGROUP_MEMORY;
            }
            if flags & 12 != 0 {
                sem |= spirv::MemorySemantics::UNIFORM_MEMORY | spirv::MemorySemantics::IMAGE_MEMORY;
            }
            let scope = if flags & 8 != 0 { spirv::Scope::Device } else { spirv::Scope::Workgroup };
            let mem = c.cu(scope as u32);
            let s = c.cu(sem.bits());
            if flags & 1 != 0 {
                let wg = c.cu(spirv::Scope::Workgroup as u32);
                c.b.control_barrier(wg, mem, s)?;
            } else {
                c.b.memory_barrier(mem, s)?;
            }
        }
        // emit, cut, emitthencut, and their _stream forms (stream 0 only).
        19 | 9 | 20 | 117 | 118 | 119 => {
            if let Some(s) = o.first() {
                if Ctx::imm_index(s, 0)? != 0 {
                    return bail("geometry stream other than 0");
                }
            }
            if matches!(i.op, 19 | 20 | 117 | 119) {
                c.epilogue()?;
                c.b.emit_vertex()?;
            }
            if matches!(i.op, 9 | 20 | 118 | 119) {
                c.b.end_primitive()?;
            }
            return Ok(());
        }
        other => return bail(format!("instruction {}", crate::opcode_name(other))),
    }
    Ok(())
}

fn tex_of(c: &Ctx, o: &Operand) -> R<Tex> {
    let slot = Ctx::imm_index(o, 0)?;
    c.texs.get(&slot).copied().ok_or_else(|| Error(format!("undeclared t{slot}")))
}

/// Sample offsets from the extended opcode token, as a ConstOffset operand.
fn const_offset(c: &mut Ctx, i: &Instr, n: u32) -> Option<Word> {
    let e = i.ext.iter().find(|e| *e & 0x3f == 1)?;
    let sx = |s: u32| (((e >> s) & 0xf) as i32) << 28 >> 28;
    let (u, v, w) = (sx(9), sx(13), sx(17));
    if u == 0 && v == 0 && w == 0 {
        return None;
    }
    let ti = c.t_i;
    let comps: Vec<Word> = [u, v, w][..n as usize].iter().map(|&x| c.ci(x)).collect();
    if n == 1 {
        return Some(comps[0]);
    }
    let vt = c.b.type_vector(ti, n);
    Some(c.b.constant_composite(vt, comps))
}

fn texture_op(c: &mut Ctx, i: &Instr) -> R<()> {
    let o = &i.operands;
    let f4 = c.vec(Ty::F);
    // Offsets apply to the non-array coordinates.
    let spatial = |t: &Tex| if t.dim == 6 || t.dim == 10 { 3 } else if t.arrayed { t.coords - 1 } else { t.coords };
    match i.op {
        69..=74 | 109 => {
            let (tex_op, samp_op) = (&o[2], &o[3]);
            let t = tex_of(c, tex_op)?;
            let slot = Ctx::imm_index(samp_op, 0)?;
            let samp = *c.samplers.get(&slot).ok_or("undeclared sampler")?;
            let img = c.b.load(t.img_ty, None, t.var, None, [])?;
            let st = c.b.type_sampler();
            let s = c.b.load(st, None, samp, None, [])?;
            let sit = c.b.type_sampled_image(t.img_ty);
            let si = c.b.sampled_image(sit, None, img, s)?;
            let coord = c.src_n(&o[1], Ty::F, t.coords)?;
            let rt = c.vec(t.sampled);
            let off = const_offset(c, i, spatial(&t));
            let mut ops = spirv::ImageOperands::NONE;
            let mut params = vec![];
            let result = match i.op {
                69 => {
                    if let Some(off) = off {
                        ops |= spirv::ImageOperands::CONST_OFFSET;
                        params.push(Op::IdRef(off));
                    }
                    c.b.image_sample_implicit_lod(rt, None, si, coord, (!ops.is_empty()).then_some(ops), params)?
                }
                72 | 74 => {
                    let x = c.scalar(&o[4], Ty::F)?;
                    ops |= if i.op == 72 { spirv::ImageOperands::LOD } else { spirv::ImageOperands::BIAS };
                    params.push(Op::IdRef(x));
                    if let Some(off) = off {
                        ops |= spirv::ImageOperands::CONST_OFFSET;
                        params.push(Op::IdRef(off));
                    }
                    if i.op == 72 {
                        c.b.image_sample_explicit_lod(rt, None, si, coord, ops, params)?
                    } else {
                        c.b.image_sample_implicit_lod(rt, None, si, coord, Some(ops), params)?
                    }
                }
                73 => {
                    let n = spatial(&t);
                    let dx = c.src_n(&o[4], Ty::F, n)?;
                    let dy = c.src_n(&o[5], Ty::F, n)?;
                    ops |= spirv::ImageOperands::GRAD;
                    params.extend([Op::IdRef(dx), Op::IdRef(dy)]);
                    if let Some(off) = off {
                        ops |= spirv::ImageOperands::CONST_OFFSET;
                        params.push(Op::IdRef(off));
                    }
                    c.b.image_sample_explicit_lod(rt, None, si, coord, ops, params)?
                }
                70 | 71 => {
                    let dref = c.scalar(&o[4], Ty::F)?;
                    let tf = c.t_f;
                    let r = if i.op == 71 {
                        let zero = c.cf(0.0);
                        ops |= spirv::ImageOperands::LOD;
                        params.push(Op::IdRef(zero));
                        if let Some(off) = off {
                            ops |= spirv::ImageOperands::CONST_OFFSET;
                            params.push(Op::IdRef(off));
                        }
                        c.b.image_sample_dref_explicit_lod(tf, None, si, coord, dref, ops, params)?
                    } else {
                        if let Some(off) = off {
                            ops |= spirv::ImageOperands::CONST_OFFSET;
                            params.push(Op::IdRef(off));
                        }
                        c.b.image_sample_dref_implicit_lod(tf, None, si, coord, dref, (!ops.is_empty()).then_some(ops), params)?
                    };
                    c.b.composite_construct(f4, None, [r, r, r, r])?
                }
                _ => {
                    // gather4: component chosen by the sampler operand's swizzle
                    let comp = Ctx::swizzle_of(samp_op)[0];
                    let comp = c.cu(comp);
                    if let Some(off) = off {
                        ops |= spirv::ImageOperands::CONST_OFFSET;
                        params.push(Op::IdRef(off));
                    }
                    c.b.image_gather(rt, None, si, coord, comp, (!ops.is_empty()).then_some(ops), params)?
                }
            };
            let result = swizzle_result(c, result, tex_op, t.sampled)?;
            c.dst(&o[0], result, t.sampled, i.saturate)
        }
        45 | 46 => {
            // ld / ld_ms: integer coords, mip in the last component (not for buffers/MS)
            let t = tex_of(c, &o[2])?;
            let img = c.b.load(t.img_ty, None, t.var, None, [])?;
            let all = c.src(&o[1], Ty::I)?;
            let ti = c.t_i;
            let coord = if t.coords == 1 {
                c.b.composite_extract(ti, None, all, [0])?
            } else {
                let vt = c.b.type_vector(ti, t.coords);
                c.b.vector_shuffle(vt, None, all, all, 0..t.coords)?
            };
            let rt = c.vec(t.sampled);
            let mut ops = spirv::ImageOperands::NONE;
            let mut params = vec![];
            if t.ms {
                let s = c.scalar(&o[3], Ty::I)?;
                ops |= spirv::ImageOperands::SAMPLE;
                params.push(Op::IdRef(s));
            } else if !t.is_buffer {
                let lod = c.b.composite_extract(ti, None, all, [3])?;
                ops |= spirv::ImageOperands::LOD;
                params.push(Op::IdRef(lod));
            }
            if let Some(off) = const_offset(c, i, spatial(&t)) {
                ops |= spirv::ImageOperands::CONST_OFFSET;
                params.push(Op::IdRef(off));
            }
            let r = c.b.image_fetch(rt, None, img, coord, (!ops.is_empty()).then_some(ops), params)?;
            let r = swizzle_result(c, r, &o[2], t.sampled)?;
            c.dst(&o[0], r, t.sampled, false)
        }
        61 => {
            // resinfo dest, mip, t#: (w, h, d|layers, levels); type from control bits
            let t = tex_of(c, &o[2])?;
            let img = c.b.load(t.img_ty, None, t.var, None, [])?;
            let mip = c.scalar(&o[1], Ty::I)?;
            let tu = c.t_u;
            let ti = c.t_i;
            let size_n = t.coords - if t.dim == 6 || t.dim == 10 { 1 } else { 0 };
            let st = if size_n == 1 { ti } else { c.b.type_vector(ti, size_n) };
            let size = c.b.image_query_size_lod(st, None, img, mip)?;
            let levels = c.b.image_query_levels(ti, None, img)?;
            let mut comps = vec![];
            for k in 0..3 {
                comps.push(if k < size_n {
                    let s = if size_n == 1 { size } else { c.b.composite_extract(ti, None, size, [k])? };
                    c.b.bitcast(tu, None, s)?
                } else {
                    c.cu(0)
                });
            }
            comps.push(c.b.bitcast(tu, None, levels)?);
            let u4 = c.vec(Ty::U);
            let r = c.b.composite_construct(u4, None, comps)?;
            let kind = (i.control) & 3;
            let (r, ty) = if kind == 2 {
                (r, Ty::U)
            } else {
                let f = c.b.convert_u_to_f(f4, None, r)?;
                if kind == 1 {
                    let one = c.splat(Ty::F, 1f32.to_bits());
                    let rc = c.b.f_div(f4, None, one, f)?;
                    // levels stays as count, only sizes are reciprocal
                    let sel: Vec<u32> = vec![0, 1, 2, 7];
                    (c.b.vector_shuffle(f4, None, rc, f, sel)?, Ty::F)
                } else {
                    (f, Ty::F)
                }
            };
            let r = swizzle_result(c, r, &o[2], ty)?;
            c.dst(&o[0], r, ty, false)
        }
        _ => unreachable!(),
    }
}

fn swizzle_result(c: &mut Ctx, v: Word, res: &Operand, t: Ty) -> R<Word> {
    let s = Ctx::swizzle_of(res);
    if s == [0, 1, 2, 3] {
        return Ok(v);
    }
    let vt = c.vec(t);
    Ok(c.b.vector_shuffle(vt, None, v, v, s)?)
}

fn mem_of(c: &Ctx, o: &Operand) -> R<Mem> {
    let slot = Ctx::imm_index(o, 0)?;
    c.mems.get(&(o.ty, slot)).copied().ok_or_else(|| Error(format!("undeclared memory {}#{slot}", o.ty)))
}

/// Word address for raw (byte offset) or structured (index, byte offset) access.
fn word_addr(c: &mut Ctx, stride: u32, a: &Operand, b: Option<&Operand>) -> R<Word> {
    let tu = c.t_u;
    let bytes = if stride == 0 {
        c.scalar(a, Ty::U)?
    } else {
        let idx = c.scalar(a, Ty::U)?;
        let off = c.scalar(b.unwrap(), Ty::U)?;
        let s = c.cu(stride);
        let m = c.b.i_mul(tu, None, idx, s)?;
        c.b.i_add(tu, None, m, off)?
    };
    let two = c.cu(2);
    Ok(c.b.shift_right_logical(tu, None, bytes, two)?)
}

fn word_ptr(c: &mut Ctx, m: Mem, w: Word) -> R<Word> {
    let Mem::Words { var, ptr_ty, in_struct, len, .. } = m else { return bail("not word memory") };
    let w = if in_struct {
        w
    } else {
        let l = c.cu(len);
        let tu = c.t_u;
        c.b.ext_inst(tu, None, c.glsl, GLSL_UMIN, [Op::IdRef(w), Op::IdRef(l)])?
    };
    Ok(if in_struct {
        let z = c.cu(0);
        c.b.access_chain(ptr_ty, None, var, [z, w])?
    } else {
        c.b.access_chain(ptr_ty, None, var, [w])?
    })
}

fn note_uav(c: &mut Ctx, o: &Operand, bits: u8) {
    if o.ty == optype::UAV {
        if let Ok(slot) = Ctx::imm_index(o, 0) {
            *c.uav_access.entry(slot).or_default() |= bits;
        }
    }
}

fn memory_op(c: &mut Ctx, i: &Instr) -> R<()> {
    let o = &i.operands;
    match i.op {
        163 => note_uav(c, &o[2], ACCESS_READ),
        165 => note_uav(c, &o[2], ACCESS_READ),
        167 => note_uav(c, &o[3], ACCESS_READ),
        _ => note_uav(c, &o[0], ACCESS_WRITE),
    }
    let tu = c.t_u;
    let u4 = c.vec(Ty::U);
    match i.op {
        163 => {
            // ld_uav_typed dest, addr, u#
            let Mem::Image(t) = mem_of(c, &o[2])? else { return bail("ld_uav_typed on non-image") };
            let img = c.b.load(t.img_ty, None, t.var, None, [])?;
            let coord = c.src_n(&o[1], Ty::I, t.coords)?;
            let rt = c.vec(t.sampled);
            let r = c.b.image_read(rt, None, img, coord, None, [])?;
            let r = swizzle_result(c, r, &o[2], t.sampled)?;
            c.dst(&o[0], r, t.sampled, false)
        }
        164 => {
            // store_uav_typed u#, addr, value
            let Mem::Image(t) = mem_of(c, &o[0])? else { return bail("store_uav_typed on non-image") };
            let img = c.b.load(t.img_ty, None, t.var, None, [])?;
            let coord = c.src_n(&o[1], Ty::I, t.coords)?;
            let v = c.src(&o[2], t.sampled)?;
            c.b.image_write(img, coord, v, None, [])?;
            Ok(())
        }
        165 | 167 => {
            // ld_raw dest, offset, mem  /  ld_structured dest, index, offset, mem
            let mo = if i.op == 165 { &o[2] } else { &o[3] };
            let m = mem_of(c, mo)?;
            let Mem::Words { stride, .. } = m else { return bail("raw load from image") };
            let base = if i.op == 165 { word_addr(c, 0, &o[1], None)? } else { word_addr(c, stride.max(1), &o[1], Some(&o[2]))? };
            let s = Ctx::swizzle_of(mo);
            let mask = Ctx::mask_of(&o[0]);
            let mut comps = vec![];
            for k in 0..4 {
                if mask & (1 << k) == 0 {
                    comps.push(c.cu(0));
                    continue;
                }
                let off = c.cu(s[k]);
                let w = c.b.i_add(tu, None, base, off)?;
                let p = word_ptr(c, m, w)?;
                comps.push(c.b.load(tu, None, p, None, [])?);
            }
            let r = c.b.composite_construct(u4, None, comps)?;
            c.dst(&o[0], r, Ty::U, false)
        }
        166 | 168 => {
            // store_raw mem, offset, value  /  store_structured mem, index, offset, value
            let m = mem_of(c, &o[0])?;
            let Mem::Words { stride, .. } = m else { return bail("raw store to image") };
            let (base, val) = if i.op == 166 {
                (word_addr(c, 0, &o[1], None)?, c.src(&o[2], Ty::U)?)
            } else {
                (word_addr(c, stride.max(1), &o[1], Some(&o[2]))?, c.src(&o[3], Ty::U)?)
            };
            let mask = Ctx::mask_of(&o[0]);
            let mut n = 0;
            for k in 0..4u32 {
                if mask & (1 << k) == 0 {
                    continue;
                }
                let off = c.cu(n);
                n += 1;
                let w = c.b.i_add(tu, None, base, off)?;
                let p = word_ptr(c, m, w)?;
                let x = c.b.composite_extract(tu, None, val, [k])?;
                c.b.store(p, x, None, [])?;
            }
            Ok(())
        }
        _ => bail(format!("instruction {}", crate::opcode_name(i.op))),
    }
}

fn atomic_op(c: &mut Ctx, i: &Instr) -> R<()> {
    let o = &i.operands;
    let tu = c.t_u;
    // imm_* forms return the old value into o[0]; the target follows.
    let returns = i.op >= 178;
    let (dest, target, rest) = if returns { (Some(&o[0]), &o[1], &o[2..]) } else { (None, &o[0], &o[1..]) };
    note_uav(c, target, ACCESS_ATOMIC);
    let m = mem_of(c, target)?;
    let ptr = match m {
        Mem::Words { stride, .. } => {
            let w = if stride == 0 {
                word_addr(c, 0, &rest[0], None)?
            } else {
                // structured address is (index, offset) in one operand's .xy
                let a = c.src(&rest[0], Ty::U)?;
                let idx = c.b.composite_extract(tu, None, a, [0])?;
                let off = c.b.composite_extract(tu, None, a, [1])?;
                let s = c.cu(stride);
                let mm = c.b.i_mul(tu, None, idx, s)?;
                let bytes = c.b.i_add(tu, None, mm, off)?;
                let two = c.cu(2);
                c.b.shift_right_logical(tu, None, bytes, two)?
            };
            word_ptr(c, m, w)?
        }
        Mem::Image(t) => {
            let coord = c.src_n(&rest[0], Ty::I, t.coords)?;
            let z = c.cu(0);
            let st = c.scal(t.sampled);
            let pt = c.ptr(spirv::StorageClass::Image, st);
            c.b.image_texel_pointer(pt, None, t.var, coord, z)?
        }
    };
    let scope = c.cu(if target.ty == optype::TGSM { spirv::Scope::Workgroup } else { spirv::Scope::Device } as u32);
    let sem = c.cu(0);
    let val = c.scalar(&rest[1], Ty::U)?;
    let r = match i.op {
        169 | 181 => c.b.atomic_and(tu, None, ptr, scope, sem, val)?,
        170 | 182 => c.b.atomic_or(tu, None, ptr, scope, sem, val)?,
        171 | 183 => c.b.atomic_xor(tu, None, ptr, scope, sem, val)?,
        173 | 180 => c.b.atomic_i_add(tu, None, ptr, scope, sem, val)?,
        176 | 188 => c.b.atomic_u_max(tu, None, ptr, scope, sem, val)?,
        177 | 189 => c.b.atomic_u_min(tu, None, ptr, scope, sem, val)?,
        174 | 186 => c.b.atomic_s_max(tu, None, ptr, scope, sem, val)?,
        175 | 187 => c.b.atomic_s_min(tu, None, ptr, scope, sem, val)?,
        184 => c.b.atomic_exchange(tu, None, ptr, scope, sem, val)?,
        172 | 185 => {
            let cmp = val;
            let new = c.scalar(&rest[2], Ty::U)?;
            c.b.atomic_compare_exchange(tu, None, ptr, scope, sem, sem, new, cmp)?
        }
        other => return bail(format!("instruction {}", crate::opcode_name(other))),
    };
    if let Some(d) = dest {
        let r4 = c.widen(r, 1)?;
        c.dst(d, r4, Ty::U, false)?;
    }
    Ok(())
}

/// Specialization constant the backend sets to the bound render target's sample count
/// (D3D's `sample_info rasterizer` has no SPIR-V built-in).
pub const SPEC_RASTERIZER_SAMPLES: u32 = 0;

/// D3D11 standard sample positions in 1/16 pixel, for 1, 2, 4, 8 and 16 samples,
/// stored back to back: the pattern for n samples starts at index n - 1.
const SAMPLE_POSITIONS: [(i32, i32); 31] = [
    (0, 0),
    (4, 4), (-4, -4),
    (-2, -6), (6, -2), (-6, 2), (2, 6),
    (1, -3), (-1, 3), (5, 1), (-3, -5), (-5, 5), (-7, -1), (3, 7), (7, -7),
    (1, 1), (-1, -3), (-3, 2), (4, -1), (-5, -2), (2, 5), (5, 3), (3, -5),
    (-2, 6), (0, -7), (-4, -6), (-6, 4), (-8, 0), (7, -4), (6, 7), (-7, -8),
];

fn sample_count(c: &mut Ctx, o: &Operand) -> R<Word> {
    let tu = c.t_u;
    if o.ty == optype::RESOURCE {
        let t = tex_of(c, o)?;
        let img = c.b.load(t.img_ty, None, t.var, None, [])?;
        let ti = c.t_i;
        let n = c.b.image_query_samples(ti, None, img)?;
        return Ok(c.b.bitcast(tu, None, n)?);
    }
    let id = c.b.spec_constant_bit32(tu, 1);
    c.b.decorate(id, spirv::Decoration::SpecId, [Op::LiteralBit32(SPEC_RASTERIZER_SAMPLES)]);
    Ok(id)
}

fn sample_info_op(c: &mut Ctx, i: &Instr) -> R<()> {
    let o = &i.operands;
    let tu = c.t_u;
    let tf = c.t_f;
    if i.op == 111 {
        // sample_info dest, t#|rasterizer: count in .x; _uint form keeps it integer
        let n = sample_count(c, &o[1])?;
        let as_uint = i.control & 1 != 0;
        let v = if as_uint { c.widen(n, 1)? } else {
            let f = c.b.convert_u_to_f(tf, None, n)?;
            let f = c.b.bitcast(tu, None, f)?;
            c.widen(f, 1)?
        };
        let v = swizzle_result(c, v, &o[1], Ty::U)?;
        return c.dst(&o[0], v, Ty::U, false);
    }
    // sample_pos dest, t#|rasterizer, index: (x, y) offset from the pixel center
    let n = sample_count(c, &o[1])?;
    let idx = c.scalar(&o[2], Ty::U)?;
    let f2 = c.b.type_vector(tf, 2);
    let len = c.cu(SAMPLE_POSITIONS.len() as u32);
    let at = c.b.type_array(f2, len);
    let entries: Vec<Word> = SAMPLE_POSITIONS
        .iter()
        .map(|&(x, y)| {
            let (x, y) = (c.cf(x as f32 / 16.0), c.cf(y as f32 / 16.0));
            c.b.constant_composite(f2, [x, y])
        })
        .collect();
    let table = c.b.constant_composite(at, entries);
    let one = c.cu(1);
    let base = c.b.i_sub(tu, None, n, one)?;
    let at_idx = c.b.i_add(tu, None, base, idx)?;
    let tb = c.t_bool;
    let in_range = c.b.u_less_than(tb, None, idx, n)?;
    let pf = c.ptr(spirv::StorageClass::Function, at);
    // Indexing a constant array needs it in memory; one function variable per use.
    let var = c.b.variable(pf, None, spirv::StorageClass::Function, None);
    c.b.store(var, table, None, [])?;
    let pe = c.ptr(spirv::StorageClass::Function, f2);
    let p = c.b.access_chain(pe, None, var, [at_idx])?;
    let pos = c.b.load(f2, None, p, None, [])?;
    let zero2 = {
        let z = c.cf(0.0);
        c.b.constant_composite(f2, [z, z])
    };
    let b2 = c.b.type_vector(tb, 2);
    let cond = c.b.composite_construct(b2, None, [in_range, in_range])?;
    let pos = c.b.select(f2, None, cond, pos, zero2)?;
    let z = c.cf(0.0);
    let x = c.b.composite_extract(tf, None, pos, [0])?;
    let y = c.b.composite_extract(tf, None, pos, [1])?;
    let f4 = c.vec(Ty::F);
    let v = c.b.composite_construct(f4, None, [x, y, z, z])?;
    let v = swizzle_result(c, v, &o[1], Ty::F)?;
    c.dst(&o[0], v, Ty::F, false)
}
