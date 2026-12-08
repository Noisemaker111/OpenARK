//! Texture sampling, gather, load, resinfo, and sample-info SPIR-V emission.
use super::*;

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

pub(super) fn texture_op(c: &mut Ctx, i: &Instr) -> R<()> {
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

pub(super) fn swizzle_result(c: &mut Ctx, v: Word, res: &Operand, t: Ty) -> R<Word> {
    let s = Ctx::swizzle_of(res);
    if s == [0, 1, 2, 3] {
        return Ok(v);
    }
    let vt = c.vec(t);
    Ok(c.b.vector_shuffle(vt, None, v, v, s)?)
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

pub(super) fn sample_info_op(c: &mut Ctx, i: &Instr) -> R<()> {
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
