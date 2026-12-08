//! Scalar/vector ALU, bit ops, conversions, and structured control-flow SPIR-V emission.
use super::*;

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

pub(super) fn emit(c: &mut Ctx, ins: &[Instr], k: usize) -> R<()> {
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
        69..=74 | 109 | 45 | 46 | 61 => tex::texture_op(c, i)?,
        110 | 111 => tex::sample_info_op(c, i)?,
        163..=168 => mem::memory_op(c, i)?,
        178 | 179 => {
            // imm_atomic_alloc / consume: D3D's hidden append counter. Unreal's Vulkan
            // RHI has no UAV counters (FVulkanUnorderedAccessView holds none), so there
            // is nothing to count with; answer "no room" (all ones), an index past any
            // buffer, so the shader's store or load at it is out of bounds and dropped
            // (robust buffer access, as D3D11 drops them). ARK's only use is the light
            // propagation volume's light list, which then stays empty.
            super::mem::note_uav(c, &o[1], ACCESS_ATOMIC);
            let full = c.cu(u32::MAX);
            let r = c.b.composite_construct(u4, None, [full, full, full, full])?;
            c.dst(&o[0], r, Ty::U, false)?
        }
        169..=189 => mem::atomic_op(c, i)?,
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
