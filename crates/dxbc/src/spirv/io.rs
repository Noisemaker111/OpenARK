//! Shader input/output signature declarations, built-ins, resource bindings, and entry prologue.
use super::*;

pub(super) fn decorate_binding(c: &mut Ctx, var: Word, b: Binding) {
    c.b.decorate(var, spirv::Decoration::DescriptorSet, [Op::LiteralBit32(c.set)]);
    c.b.decorate(var, spirv::Decoration::Binding, [Op::LiteralBit32(b.binding)]);
    c.bindings.push(Binding { set: c.set, ..b });
}

pub(super) fn binding(binding: u32, kind: BindingKind, slot: u32) -> Binding {
    Binding { set: 0, binding, kind, slot, dim: 0, ty: Ty::U, stride: 0, size: 0, access: 0 }
}

/// One variable per built-in: SPIR-V allows a built-in to be declared only once.
pub(super) fn builtin_var(c: &mut Ctx, sc: spirv::StorageClass, ty: Word, bi: spirv::BuiltIn) -> Word {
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
pub(super) fn declare_io(c: &mut Ctx, inputs: &[Element], outputs: &[Element], ins: &[Instr]) -> R<()> {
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
pub(super) enum Source {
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

pub(super) fn prologue(c: &mut Ctx) -> R<()> {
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

pub(super) fn declare(c: &mut Ctx, i: &Instr, early_depth: &mut bool) -> R<()> {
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
