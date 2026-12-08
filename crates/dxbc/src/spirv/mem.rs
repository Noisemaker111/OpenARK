//! Raw/structured/typed UAV, TGSM, and atomic SPIR-V emission.
use super::tex::swizzle_result;
use super::*;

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

pub(super) fn note_uav(c: &mut Ctx, o: &Operand, bits: u8) {
    if o.ty == optype::UAV {
        if let Ok(slot) = Ctx::imm_index(o, 0) {
            *c.uav_access.entry(slot).or_default() |= bits;
        }
    }
}

pub(super) fn memory_op(c: &mut Ctx, i: &Instr) -> R<()> {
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

pub(super) fn atomic_op(c: &mut Ctx, i: &Instr) -> R<()> {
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
