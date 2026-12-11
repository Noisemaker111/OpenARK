//! SPIR-V builder context helpers: constant interning, operand reads/writes, bitcasts, and return epilogue.
use super::*;

impl Ctx {
    pub(super) fn c(&mut self, ty: Word, v: u32) -> Word {
        if let Some(&id) = self.consts.get(&(ty, v)) {
            return id;
        }
        let id = self.b.constant_bit32(ty, v);
        self.consts.insert((ty, v), id);
        id
    }
    pub(super) fn cu(&mut self, v: u32) -> Word {
        let t = self.t_u;
        self.c(t, v)
    }
    pub(super) fn ci(&mut self, v: i32) -> Word {
        let t = self.t_i;
        self.c(t, v as u32)
    }
    pub(super) fn cf(&mut self, v: f32) -> Word {
        let t = self.t_f;
        self.c(t, v.to_bits())
    }
    pub(super) fn scal(&self, t: Ty) -> Word {
        match t {
            Ty::F => self.t_f,
            Ty::I => self.t_i,
            Ty::U => self.t_u,
        }
    }
    pub(super) fn vec(&self, t: Ty) -> Word {
        self.v4[t as usize]
    }
    pub(super) fn splat(&mut self, t: Ty, v: u32) -> Word {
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
    pub(super) fn vec_n(&mut self, t: Ty, n: u32) -> Word {
        let s = self.scal(t);
        if n == 1 { s } else { self.b.type_vector(s, n) }
    }
    pub(super) fn ptr(&mut self, sc: spirv::StorageClass, t: Word) -> Word {
        self.b.type_pointer(None, sc, t)
    }
    pub(super) fn ensure_block(&mut self) -> R<()> {
        if self.terminated {
            self.b.begin_block(None)?;
            self.terminated = false;
        }
        Ok(())
    }
    pub(super) fn branch(&mut self, target: Word) -> R<()> {
        if !self.terminated {
            self.b.branch(target)?;
            self.terminated = true;
        }
        Ok(())
    }
    pub(super) fn label(&mut self, l: Word) -> R<()> {
        self.branch(l)?;
        self.b.begin_block(Some(l))?;
        self.terminated = false;
        Ok(())
    }

    /// D3D11 flushes 32-bit denormals to signed zero on the inputs of every float
    /// operation, comparisons included. The DenormFlushToZero mode covers arithmetic,
    /// but drivers compare denormals as-is, so a denormal reads as above zero.
    pub(super) fn flush(&mut self, v: Word) -> R<Word> {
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
    pub(super) fn record(&mut self, at: u32, tag: u32) -> R<()> {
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

    pub(super) fn bitcast(&mut self, v: Word, from: Ty, to: Ty, n: u32) -> R<Word> {
        if from == to {
            return Ok(v);
        }
        let t = self.vec_n(to, n);
        Ok(self.b.bitcast(t, None, v)?)
    }

    // ---- operand reading -------------------------------------------------

    pub(super) fn index(&mut self, i: &Index) -> R<Word> {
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
    pub(super) fn index_in(&mut self, i: &Index, len: u32) -> R<Word> {
        if let Index::Imm(n) = i {
            return Ok(self.cu((*n).min(len)));
        }
        let v = self.index(i)?;
        let l = self.cu(len);
        let tu = self.t_u;
        Ok(self.b.ext_inst(tu, None, self.glsl, GLSL_UMIN, [Op::IdRef(v), Op::IdRef(l)])?)
    }

    pub(super) fn imm_index(o: &Operand, k: usize) -> R<u32> {
        match o.index.get(k) {
            Some(Index::Imm(n)) => Ok(*n),
            _ => bail("expected an immediate register index"),
        }
    }

    /// The register as a raw uvec4, before swizzle.
    pub(super) fn raw(&mut self, o: &Operand) -> R<Word> {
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
    pub(super) fn widen(&mut self, v: Word, n: u32) -> R<Word> {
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

    pub(super) fn swizzle_of(o: &Operand) -> [u32; 4] {
        match o.comps {
            Comps::Swizzle(s) => s.map(|c| c as u32),
            Comps::Select(c) => [c as u32; 4],
            Comps::Mask(_) | Comps::None => [0, 1, 2, 3],
            Comps::One => [0; 4],
        }
    }

    /// Source operand as a vec4 of `t`, swizzled, with its modifier applied.
    pub(super) fn src(&mut self, o: &Operand, t: Ty) -> R<Word> {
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

    pub(super) fn modify(&mut self, v: Word, m: Modifier, t: Ty) -> R<Word> {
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
    pub(super) fn scalar(&mut self, o: &Operand, t: Ty) -> R<Word> {
        let v = self.src(o, t)?;
        let st = self.scal(t);
        Ok(self.b.composite_extract(st, None, v, [0])?)
    }

    /// First n components of a source as a vector (or scalar for n=1).
    pub(super) fn src_n(&mut self, o: &Operand, t: Ty, n: u32) -> R<Word> {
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

    pub(super) fn mask_of(o: &Operand) -> u8 {
        match o.comps {
            Comps::Mask(m) => m,
            Comps::One => 1,
            _ => 0xf,
        }
    }

    /// Writes a vec4 of `t` to the destination, respecting its write mask.
    pub(super) fn dst(&mut self, o: &Operand, v: Word, t: Ty, saturate: bool) -> R<()> {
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

    pub(super) fn bool_to_mask(&mut self, b: Word) -> R<Word> {
        let all = self.splat(Ty::U, !0);
        let none = self.splat(Ty::U, 0);
        let u4 = self.vec(Ty::U);
        Ok(self.b.select(u4, None, b, all, none)?)
    }

    pub(super) fn nonzero(&mut self, v: Word, scalar: bool) -> R<Word> {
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
    pub(super) fn test(&mut self, ins: &Instr, o: &Operand) -> R<Word> {
        let v = self.scalar(o, Ty::U)?;
        let tb = self.t_bool;
        let z = self.cu(0);
        let nonzero = ins.control & (1 << 7) != 0;
        Ok(if nonzero { self.b.i_not_equal(tb, None, v, z)? } else { self.b.i_equal(tb, None, v, z)? })
    }

    pub(super) fn glsl1(&mut self, t: Ty, op: u32, a: Word) -> R<Word> {
        let vt = self.vec(t);
        Ok(self.b.ext_inst(vt, None, self.glsl, op, [Op::IdRef(a)])?)
    }
    pub(super) fn glsl2(&mut self, t: Ty, op: u32, a: Word, b: Word) -> R<Word> {
        let vt = self.vec(t);
        Ok(self.b.ext_inst(vt, None, self.glsl, op, [Op::IdRef(a), Op::IdRef(b)])?)
    }

    pub(super) fn mask31(&mut self, v: Word) -> R<Word> {
        let m = self.splat(Ty::U, 31);
        let u4 = self.vec(Ty::U);
        Ok(self.b.bitwise_and(u4, None, v, m)?)
    }

    // ---- returns -----------------------------------------------------------

    pub(super) fn epilogue(&mut self) -> R<()> {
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

    pub(super) fn ret(&mut self) -> R<()> {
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
