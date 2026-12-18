//! UE 4.5 / ASE `UObject::ProcessInternal` and `FFrame::Step` bytecode interpreter.

use crate::frame::{Frame, LValue, read_lvalue, write_lvalue};
use crate::host::{FunctionTarget, VmError, VmHost};
use crate::opcode::{CastToken, Opcode};
use crate::program::{CompiledArg, CompiledExpr, CompiledFunction, SymbolRef};
use crate::value::{DelegateRef, FText, ObjectId, Quat, Rotator, Transform, Value, Vec3};
use std::collections::BTreeMap;

/// Default UE 4.5 runaway loop limit (matches `GMaximumLoopIterationCount` = 1,000,000).
pub const DEFAULT_STEP_LIMIT: u64 = 1_000_000;
/// Default max nested Blueprint call stack depth.
pub const DEFAULT_CALL_DEPTH_LIMIT: usize = 128;

/// Result of executing a Blueprint function call.
#[derive(Clone, Debug, PartialEq)]
pub struct CallResult {
    /// Return value evaluated by `EX_Return` (or `Value::None` when `EX_Return(EX_Nothing)`).
    pub return_value: Value,
    /// Values of all declared `CPF_OutParm` parameters at function exit (keyed by parameter name).
    pub out_params: BTreeMap<String, Value>,
    /// Total bytecode expressions stepped during this execution.
    pub steps: u64,
}

/// Stateful Kismet bytecode VM configuration & execution driver.
#[derive(Clone, Debug)]
pub struct Vm {
    pub step_limit: u64,
    pub call_depth_limit: usize,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        Self { step_limit: DEFAULT_STEP_LIMIT, call_depth_limit: DEFAULT_CALL_DEPTH_LIMIT }
    }

    /// Executes a compiled Blueprint function directly on `object` with positional `args`.
    /// Mutates `args` in place for `out`/`ref` parameters and returns [`CallResult`].
    pub fn exec_function<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        object: ObjectId,
        func: &CompiledFunction,
        args: &mut [Value],
    ) -> Result<CallResult, VmError> {
        let mut frames: Vec<Frame> = Vec::with_capacity(8);
        let mut steps: u64 = 0;
        let out_lvals: Vec<Option<LValue>> = vec![None; args.len()];
        let (ret, out_params) = self.run_frame(host, &mut frames, &mut steps, object, func, args, &out_lvals)?;
        Ok(CallResult { return_value: ret, out_params, steps })
    }

    /// Resolves and calls `func_name` on `object` via `host`.
    pub fn call_by_name<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        object: ObjectId,
        func_name: &str,
        args: &mut [Value],
    ) -> Result<CallResult, VmError> {
        let target = host
            .resolve_function(Some(object), None, func_name)
            .ok_or_else(|| VmError::FunctionNotFound { target: Some(object), name: func_name.to_string() })?;
        match target {
            FunctionTarget::Blueprint(bp) => self.exec_function(host, object, &bp, args),
            FunctionTarget::Native { class_hint, func_name } => {
                let rv = host.call_native(Some(object), class_hint.as_deref(), &func_name, args)?;
                Ok(CallResult { return_value: rv.unwrap_or(Value::None), out_params: BTreeMap::new(), steps: 1 })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_frame<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        frames: &mut Vec<Frame>,
        steps: &mut u64,
        object: ObjectId,
        func: &CompiledFunction,
        args: &mut [Value],
        arg_lvals: &[Option<LValue>],
    ) -> Result<(Value, BTreeMap<String, Value>), VmError> {
        if frames.len() >= self.call_depth_limit {
            return Err(VmError::CallDepthExceeded { limit: self.call_depth_limit, func: func.name.clone() });
        }
        let mut frame = Frame::new(func.name.clone(), object);
        // Bind declared parameters (excluding ReturnValue which is written on return / as local).
        let call_params: Vec<_> = func.params.iter().filter(|p| p.is_parm() && !p.is_return()).collect();
        for (i, p) in call_params.iter().enumerate() {
            let val = args.get(i).cloned().unwrap_or(Value::None);
            frame.set_local(&p.name, val);
            if p.is_out()
                && let Some(Some(lval)) = arg_lvals.get(i)
            {
                frame.out_parms.insert(p.name.to_ascii_lowercase(), lval.clone());
            }
        }
        // Blueprint graphs declare temporaries for every branch. Initialize each
        // before its address first escapes instead of scanning the frame twice
        // for every unused declaration on each invocation.
        frames.push(frame);
        let depth = frames.len() - 1;

        let mut return_value = Value::None;
        let run_result: Result<(), VmError> = loop {
            let pc = frames[depth].pc;
            if pc >= func.stmts.len() {
                break Ok(());
            }
            let stmt = &func.stmts[pc];
            // Advance PC before stepping so jump opcodes can overwrite it cleanly.
            frames[depth].pc = pc + 1;
            frames[depth].most_recent_lvalue = None;

            if stmt.token == Opcode::Return as u8 {
                *steps += 1;
                if *steps > self.step_limit {
                    break Err(VmError::StepLimitExceeded { limit: self.step_limit, func: func.name.clone() });
                }
                if let Some(CompiledArg::Expr(ret_expr)) = stmt.args.first() {
                    match self.eval_expr(host, frames, steps, depth, object, func, ret_expr) {
                        Ok(v) => return_value = v,
                        Err(e) => break Err(e),
                    }
                }
                break Ok(());
            }

            if stmt.token == Opcode::EndOfScript as u8 {
                *steps += 1;
                break Ok(());
            }

            if let Err(e) = self.eval_expr(host, frames, steps, depth, object, func, stmt) {
                break Err(e);
            }
        };

        let mut finished = frames.pop().expect("frame pushed");
        run_result?;

        // Collect out parameters & write back into `args` slice for top-level callers.
        let mut out_params = BTreeMap::new();
        for (i, p) in call_params.iter().enumerate() {
            if p.is_out() {
                let val = if let Some(lval) = finished.get_out_lvalue(&p.name) {
                    read_lvalue(frames, host, lval)?
                } else {
                    finished.get_local(&p.name).cloned().unwrap_or(Value::None)
                };
                if let Some(slot) = args.get_mut(i) {
                    *slot = val.clone();
                }
                out_params.insert(p.name.clone(), val);
            }
        }
        // If `EX_Return` had `EX_Nothing` but a `CPF_ReturnParm` local was assigned, surface it.
        if matches!(return_value, Value::None)
            && let Some(rp) = func.params.iter().find(|p| p.is_return())
        {
            bind_local_default(&mut finished, func, &rp.name);
            if let Some(v) = finished.get_local(&rp.name) {
                return_value = v.clone();
            }
        }
        Ok((return_value, out_params))
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_expr<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        frames: &mut Vec<Frame>,
        steps: &mut u64,
        depth: usize,
        ctx_obj: ObjectId,
        func: &CompiledFunction,
        expr: &CompiledExpr,
    ) -> Result<Value, VmError> {
        *steps += 1;
        if *steps > self.step_limit {
            return Err(VmError::StepLimitExceeded { limit: self.step_limit, func: func.name.clone() });
        }

        let op = Opcode::from_byte(expr.token).ok_or(VmError::UnsupportedOpcode(expr.token))?;
        match op {
            // --- No-ops, terminators, debug markers ---
            Opcode::Nothing
            | Opcode::EndParmValue
            | Opcode::EndFunctionParms
            | Opcode::EndStructConst
            | Opcode::EndArray
            | Opcode::DeprecatedOp4A => Ok(Value::None),

            Opcode::EndOfScript => {
                frames[depth].pc = func.stmts.len();
                Ok(Value::None)
            }

            Opcode::Breakpoint | Opcode::Tracepoint | Opcode::WireTracepoint => {
                host.on_tracepoint(&func.name, expr.mem_offset, expr.token);
                Ok(Value::None)
            }

            // --- Literals & Constants ---
            Opcode::IntZero => Ok(Value::Int(0)),
            Opcode::IntOne => Ok(Value::Int(1)),
            Opcode::True => Ok(Value::Bool(true)),
            Opcode::False => Ok(Value::Bool(false)),
            Opcode::NoObject => Ok(Value::Object(None)),
            Opcode::NoInterface => Ok(Value::Interface { object: None, interface_class: None }),
            Opcode::SelfObj => Ok(Value::Object(Some(ctx_obj))),

            Opcode::ByteConst => Ok(Value::Byte(arg_u8(expr, 0, op.name())?)),
            Opcode::IntConstByte => Ok(Value::Int(i32::from(arg_u8(expr, 0, op.name())?))),
            Opcode::IntConst => Ok(Value::Int(arg_u32(expr, 0, op.name())? as i32)),
            Opcode::FloatConst => Ok(Value::Float(f32::from_bits(arg_u32(expr, 0, op.name())?))),
            Opcode::DoubleConst => Ok(Value::Double(f64::from_bits(arg_u64(expr, 0, op.name())?))),
            Opcode::SkipOffsetConst => Ok(Value::Int(arg_u32(expr, 0, op.name())? as i32)),

            Opcode::StringConst | Opcode::UnicodeStringConst => Ok(Value::Str(arg_str(expr, 0, op.name())?.to_string())),
            Opcode::NameConst => Ok(Value::Name(arg_name(expr, 0, op.name())?.to_string())),

            Opcode::VectorConst => {
                let w = arg_words(expr, 0, op.name())?;
                if w.len() != 3 {
                    return Err(VmError::InvalidOperand { opcode: op.name(), detail: format!("expected 3 words, got {}", w.len()) });
                }
                Ok(Value::Vector(Vec3::new(f32::from_bits(w[0]), f32::from_bits(w[1]), f32::from_bits(w[2]))))
            }

            Opcode::RotationConst => {
                let w = arg_words(expr, 0, op.name())?;
                if w.len() != 3 {
                    return Err(VmError::InvalidOperand { opcode: op.name(), detail: format!("expected 3 words, got {}", w.len()) });
                }
                Ok(Value::Rotator(Rotator::new(f32::from_bits(w[0]), f32::from_bits(w[1]), f32::from_bits(w[2]))))
            }

            Opcode::TransformConst => {
                let w = arg_words(expr, 0, op.name())?;
                if w.len() != 10 {
                    return Err(VmError::InvalidOperand { opcode: op.name(), detail: format!("expected 10 words, got {}", w.len()) });
                }
                // Verified against UObject::execTransformConst (0x1fc2ef0): Quat(xyzw), Translation(xyz), Scale3D(xyz).
                Ok(Value::Transform(Transform {
                    rotation: Quat::new(f32::from_bits(w[0]), f32::from_bits(w[1]), f32::from_bits(w[2]), f32::from_bits(w[3])),
                    translation: Vec3::new(f32::from_bits(w[4]), f32::from_bits(w[5]), f32::from_bits(w[6])),
                    scale3d: Vec3::new(f32::from_bits(w[7]), f32::from_bits(w[8]), f32::from_bits(w[9])),
                }))
            }

            Opcode::ObjectConst => {
                let sym = arg_sym(expr, 0, op.name())?;
                if sym.is_null() {
                    return Ok(Value::Object(None));
                }
                if sym.is_class {
                    return Ok(Value::Class(Some(sym.name.clone())));
                }
                let obj = host.resolve_object(&sym.full_path).or_else(|| host.resolve_object(&sym.name));
                Ok(Value::Object(obj))
            }

            Opcode::TextConst => {
                // Verified against UObject::execTextConst (0x1fc2ad0): 3 expressions (source, key, namespace).
                let source = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 0, op.name())?)?.as_str_value();
                let key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?.as_str_value();
                let namespace = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 2, op.name())?)?.as_str_value();
                let resolved = host.lookup_localized_string(if namespace.is_empty() { "GraphLiteral" } else { &namespace }, &key, &source);
                Ok(Value::Text(FText { source: resolved, key, namespace }))
            }

            Opcode::StringLocConst => {
                // Verified against UObject::execStringLocConst (0x1fc2860): 2 expressions (source, key), namespace "GraphLiteral".
                let source = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 0, op.name())?)?.as_str_value();
                let key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?.as_str_value();
                Ok(Value::Str(host.lookup_localized_string("GraphLiteral", &key, &source)))
            }

            Opcode::StructConst => {
                // Verified against UObject::execStructConst (0x1fc2f80):
                // args: [Sym(struct), U32(size), Exprs(member exprs .. EndStructConst)].
                let sym = arg_sym(expr, 0, op.name())?;
                let member_exprs = arg_exprs(expr, 2, op.name())?;
                let mut vals = Vec::new();
                for me in member_exprs {
                    if me.token == Opcode::EndStructConst as u8 {
                        break;
                    }
                    vals.push(self.eval_expr(host, frames, steps, depth, ctx_obj, func, me)?);
                }
                Ok(build_struct_value(host, &sym.name, vals))
            }

            Opcode::ArrayConst => {
                let mut items = Vec::new();
                for a in &expr.args {
                    if let CompiledArg::Exprs(list) = a {
                        for e in list {
                            if e.token == Opcode::EndArray as u8 {
                                break;
                            }
                            items.push(self.eval_expr(host, frames, steps, depth, ctx_obj, func, e)?);
                        }
                    }
                }
                Ok(Value::Array(items))
            }

            // --- Variables & LValues ---
            Opcode::LocalVariable => {
                let sym = arg_sym(expr, 0, op.name())?;
                bind_local_default(&mut frames[depth], func, &sym.name);
                let lval = LValue::Local { frame_depth: depth, name: sym.name.clone() };
                frames[depth].most_recent_lvalue = Some(lval.clone());
                read_lvalue(frames, host, &lval)
            }

            Opcode::LocalOutVariable => {
                let sym = arg_sym(expr, 0, op.name())?;
                bind_local_default(&mut frames[depth], func, &sym.name);
                let lval = frames[depth]
                    .get_out_lvalue(&sym.name)
                    .cloned()
                    .unwrap_or_else(|| LValue::Local { frame_depth: depth, name: sym.name.clone() });
                frames[depth].most_recent_lvalue = Some(lval.clone());
                read_lvalue(frames, host, &lval)
            }

            Opcode::InstanceVariable => {
                let sym = arg_sym(expr, 0, op.name())?;
                let lval = LValue::Instance { object: ctx_obj, prop: sym.name.clone() };
                frames[depth].most_recent_lvalue = Some(lval.clone());
                read_lvalue(frames, host, &lval)
            }

            Opcode::DefaultVariable => {
                if let Some(CompiledArg::Sym(sym)) = expr.args.first() {
                    frames[depth].most_recent_lvalue = None;
                    host.get_default_property(ctx_obj, &sym.name)
                } else {
                    Ok(Value::None)
                }
            }

            Opcode::StructMemberContext => {
                // Verified against UObject::execStructMemberContext (0x1fc2060):
                // args: [Sym(member_prop), Expr(struct_expr)].
                let member = arg_sym(expr, 0, op.name())?;
                let struct_expr = arg_expr(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let struct_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, struct_expr)?;
                if let Some(base) = frames[depth].most_recent_lvalue.take() {
                    let member_lval = LValue::StructField { base: Box::new(base), field: member.name.clone() };
                    frames[depth].most_recent_lvalue = Some(member_lval.clone());
                    read_lvalue(frames, host, &member_lval)
                } else {
                    // R-value struct expression: read member directly without setting an lvalue.
                    Ok(struct_val.get_struct_field(&member.name))
                }
            }

            Opcode::ArrayGetByRef => {
                let arr_expr = arg_expr(expr, 0, op.name())?;
                let idx_expr = arg_expr(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let arr_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arr_expr)?;
                let base_lval = frames[depth].most_recent_lvalue.take();
                let idx = self.eval_expr(host, frames, steps, depth, ctx_obj, func, idx_expr)?.as_i32();
                let Value::Array(items) = arr_val else {
                    frames[depth].most_recent_lvalue = None;
                    return Ok(Value::None);
                };
                if idx < 0 || (idx as usize) >= items.len() {
                    // Out-of-bounds read/ref does NOT set an lvalue (prevents silent auto-resize
                    // on `EX_Let(EX_ArrayGetByRef(...), ...)`) and returns typed zero-default.
                    frames[depth].most_recent_lvalue = None;
                    return Ok(items.first().map_or(Value::None, Value::zero_default));
                }
                let idx = idx as usize;
                if let Some(base) = base_lval {
                    let elem_lval = LValue::ArrayElem { base: Box::new(base), index: idx };
                    frames[depth].most_recent_lvalue = Some(elem_lval.clone());
                    read_lvalue(frames, host, &elem_lval)
                } else {
                    Ok(items[idx].clone())
                }
            }

            // --- Assignments (`Let` family & `SetArray`) ---
            Opcode::Let
            | Opcode::LetBool
            | Opcode::LetObj
            | Opcode::LetWeakObjPtr
            | Opcode::LetDelegate
            | Opcode::LetMulticastDelegate => {
                let lhs_expr = arg_expr(expr, 0, op.name())?;
                let rhs_expr = arg_expr(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let _ = self.eval_expr(host, frames, steps, depth, ctx_obj, func, lhs_expr)?;
                let target_lval = frames[depth].most_recent_lvalue.take();
                let rhs_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, rhs_expr)?;
                let coerced = match op {
                    Opcode::LetBool => Value::Bool(rhs_val.as_bool()),
                    Opcode::LetObj => match rhs_val {
                        Value::Object(o) | Value::WeakObject(o) => Value::Object(o),
                        Value::Class(c) => Value::Class(c),
                        Value::Interface { object, .. } => Value::Object(object),
                        Value::None => Value::Object(None),
                        other => other,
                    },
                    Opcode::LetWeakObjPtr => Value::WeakObject(rhs_val.as_object()),
                    Opcode::LetDelegate => match rhs_val {
                        Value::Delegate(d) => Value::Delegate(d),
                        _ => Value::Delegate(DelegateRef::default()),
                    },
                    Opcode::LetMulticastDelegate => match rhs_val {
                        Value::MulticastDelegate(m) => Value::MulticastDelegate(m),
                        _ => Value::MulticastDelegate(Vec::new()),
                    },
                    _ => rhs_val,
                };
                if let Some(lval) = target_lval {
                    write_lvalue(frames, host, &lval, coerced.clone())?;
                }
                Ok(coerced)
            }

            Opcode::SetArray => {
                // Verified against UObject::execSetArray (0x1fc3050):
                // args: [Expr(target_array_lval), Exprs(elements .. EndArray)].
                let target_expr = arg_expr(expr, 0, op.name())?;
                let elem_exprs = arg_exprs(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let _ = self.eval_expr(host, frames, steps, depth, ctx_obj, func, target_expr)?;
                let target_lval = frames[depth].most_recent_lvalue.take();
                let mut items = Vec::new();
                for e in elem_exprs {
                    if e.token == Opcode::EndArray as u8 {
                        break;
                    }
                    items.push(self.eval_expr(host, frames, steps, depth, ctx_obj, func, e)?);
                }
                let val = Value::Array(items);
                if let Some(lval) = target_lval {
                    write_lvalue(frames, host, &lval, val.clone())?;
                }
                Ok(val)
            }

            // --- Control Flow ---
            Opcode::Return => {
                let ret_expr = arg_expr(expr, 0, op.name())?;
                let v = self.eval_expr(host, frames, steps, depth, ctx_obj, func, ret_expr)?;
                frames[depth].pc = func.stmts.len();
                Ok(v)
            }

            Opcode::Jump => {
                let offset = arg_u32(expr, 0, op.name())?;
                let target = func.stmt_at_offset(offset).ok_or_else(|| VmError::InvalidJumpTarget { offset, func: func.name.clone() })?;
                frames[depth].pc = target;
                Ok(Value::None)
            }

            Opcode::JumpIfNot => {
                let offset = arg_u32(expr, 0, op.name())?;
                let cond = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?;
                if !cond.as_bool() {
                    let target = func.stmt_at_offset(offset).ok_or_else(|| VmError::InvalidJumpTarget { offset, func: func.name.clone() })?;
                    frames[depth].pc = target;
                }
                Ok(Value::None)
            }

            Opcode::ComputedJump => {
                let offset_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 0, op.name())?)?;
                let offset = offset_val.as_i32() as u32;
                let target = func.stmt_at_offset(offset).ok_or_else(|| VmError::InvalidJumpTarget { offset, func: func.name.clone() })?;
                frames[depth].pc = target;
                Ok(Value::None)
            }

            Opcode::PushExecutionFlow => {
                let offset = arg_u32(expr, 0, op.name())?;
                frames[depth].flow_stack.push(offset);
                Ok(Value::None)
            }

            Opcode::PopExecutionFlow => {
                let offset = frames[depth].flow_stack.pop().ok_or_else(|| VmError::EmptyFlowStack { func: func.name.clone() })?;
                let target = func.stmt_at_offset(offset).ok_or_else(|| VmError::InvalidJumpTarget { offset, func: func.name.clone() })?;
                frames[depth].pc = target;
                Ok(Value::None)
            }

            Opcode::PopExecutionFlowIfNot => {
                let cond = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 0, op.name())?)?;
                if !cond.as_bool() {
                    let offset = frames[depth].flow_stack.pop().ok_or_else(|| VmError::EmptyFlowStack { func: func.name.clone() })?;
                    let target = func.stmt_at_offset(offset).ok_or_else(|| VmError::InvalidJumpTarget { offset, func: func.name.clone() })?;
                    frames[depth].pc = target;
                }
                Ok(Value::None)
            }

            Opcode::Skip => {
                // `EX_Skip(skip_offset, expr)` wraps an expression that a short-circuiting caller may skip;
                // when stepped directly it evaluates the inner expression.
                let inner = arg_expr(expr, 1, op.name())?;
                self.eval_expr(host, frames, steps, depth, ctx_obj, func, inner)
            }

            Opcode::SwitchValue => {
                // Supports both synthetic IR `[Expr(index), Exprs([k0, v0, ..., default])]` and
                // UE4 cooked `[U16(num_cases), U32(end_offset), Expr(index), (Expr(key), U32(next), Expr(val))*num_cases, Expr(default)]`.
                if let (Some(CompiledArg::Expr(idx_expr)), Some(CompiledArg::Exprs(cases))) = (expr.args.first(), expr.args.get(1)) {
                    let key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, idx_expr)?;
                    let mut it = cases.iter();
                    while let Some(first) = it.next() {
                        if let Some(second) = it.next() {
                            let case_key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, first)?;
                            if key.ue_eq(&case_key) {
                                return self.eval_expr(host, frames, steps, depth, ctx_obj, func, second);
                            }
                        } else {
                            // Odd trailing expression is the default branch.
                            return self.eval_expr(host, frames, steps, depth, ctx_obj, func, first);
                        }
                    }
                } else if let (
                    Some(CompiledArg::U16(num_cases)),
                    Some(CompiledArg::U32(_end_offset)),
                    Some(CompiledArg::Expr(idx_expr)),
                ) = (expr.args.first(), expr.args.get(1), expr.args.get(2))
                {
                    let key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, idx_expr)?;
                    let mut pos = 3usize;
                    for _ in 0..*num_cases {
                        let Some(CompiledArg::Expr(case_key_expr)) = expr.args.get(pos) else {
                            break;
                        };
                        let val_pos = if matches!(expr.args.get(pos + 1), Some(CompiledArg::U32(_))) {
                            pos + 2
                        } else {
                            pos + 1
                        };
                        let Some(CompiledArg::Expr(case_val_expr)) = expr.args.get(val_pos) else {
                            break;
                        };
                        let case_key = self.eval_expr(host, frames, steps, depth, ctx_obj, func, case_key_expr)?;
                        if key.ue_eq(&case_key) {
                            return self.eval_expr(host, frames, steps, depth, ctx_obj, func, case_val_expr);
                        }
                        pos = val_pos + 1;
                    }
                    if let Some(CompiledArg::Expr(default_expr)) = expr.args.get(pos) {
                        return self.eval_expr(host, frames, steps, depth, ctx_obj, func, default_expr);
                    }
                }
                Ok(Value::None)
            }

            Opcode::Assert => {
                let line = arg_u16(expr, 0, op.name())?;
                let debug_mode = arg_u8(expr, 1, op.name())?;
                let cond = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 2, op.name())?)?;
                if !cond.as_bool() {
                    host.on_assert_failed(line, debug_mode, &func.name)?;
                }
                Ok(Value::None)
            }

            // --- Contexts ---
            Opcode::Context | Opcode::ContextFailSilent => {
                // Verified against UObject::ProcessContextOpcode (0x1fc1fa0):
                // args: [Expr(obj_expr), U32(skip), Sym(rval_prop), U8(kind), Expr(ctx_expr)].
                // On null receiver, `ProcessContextOpcode` zero-initializes the result using
                // `rval_prop` (`UProperty::InitializeValue`) rather than returning untyped `None`.
                let obj_expr = arg_expr(expr, 0, op.name())?;
                let ctx_expr = arg_expr(expr, 4, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let recv = self.eval_expr(host, frames, steps, depth, ctx_obj, func, obj_expr)?;
                let target_obj = match recv {
                    Value::Object(Some(id)) | Value::WeakObject(Some(id)) | Value::Interface { object: Some(id), .. } => Some(id),
                    Value::Class(Some(cls)) => host.resolve_object(&format!("Default__{cls}")).or_else(|| host.resolve_object(&cls)),
                    _ => None,
                };
                match target_obj {
                    Some(id) => self.eval_expr(host, frames, steps, depth, id, func, ctx_expr),
                    None => {
                        frames[depth].most_recent_lvalue = None;
                        Ok(rval_prop_default(expr.args.get(2)))
                    }
                }
            }

            Opcode::ClassContext => {
                if expr.args.len() >= 5 {
                    let cls_expr = arg_expr(expr, 0, op.name())?;
                    let ctx_expr = arg_expr(expr, 4, op.name())?;
                    let recv = self.eval_expr(host, frames, steps, depth, ctx_obj, func, cls_expr)?;
                    let target_obj = match recv {
                        Value::Class(Some(cls)) => host.resolve_object(&format!("Default__{cls}")).or_else(|| host.resolve_object(&cls)),
                        Value::Object(Some(id)) => Some(id),
                        _ => None,
                    };
                    if let Some(id) = target_obj {
                        return self.eval_expr(host, frames, steps, depth, id, func, ctx_expr);
                    }
                }
                frames[depth].most_recent_lvalue = None;
                Ok(rval_prop_default(expr.args.get(2)))
            }

            Opcode::InterfaceContext => {
                // Verified against UObject::execInterfaceContext (0x1fc1140):
                // unwraps FScriptInterface -> underlying UObject*.
                let inner = arg_expr(expr, 0, op.name())?;
                let v = self.eval_expr(host, frames, steps, depth, ctx_obj, func, inner)?;
                Ok(Value::Object(v.as_object()))
            }

            // --- Function Calls ---
            Opcode::VirtualFunction => {
                let func_name = arg_name(expr, 0, op.name())?;
                let parm_exprs = arg_exprs(expr, 1, op.name())?;
                self.invoke_call(host, frames, steps, depth, ctx_obj, func, None, func_name, parm_exprs)
            }

            Opcode::FinalFunction => {
                let sym = arg_sym(expr, 0, op.name())?;
                let parm_exprs = arg_exprs(expr, 1, op.name())?;
                self.invoke_call(host, frames, steps, depth, ctx_obj, func, sym.owner.as_deref(), &sym.name, parm_exprs)
            }

            // --- Casts ---
            Opcode::DynamicCast => {
                // Verified against UObject::execDynamicCast (0x141fc3280): checks `IsA` and falls back
                // to interface implementation check; failed casts yield null without aborting.
                let target_class = arg_sym(expr, 0, op.name())?;
                let obj_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?;
                match obj_val.as_object() {
                    Some(id) if host.is_a(id, &target_class.name) => Ok(Value::Object(Some(id))),
                    Some(id) if host.implements_interface(id, &target_class.name) => Ok(Value::Interface {
                        object: Some(id),
                        interface_class: Some(target_class.name.clone()),
                    }),
                    _ => Ok(Value::Object(None)),
                }
            }

            Opcode::MetaCast => {
                let target_class = arg_sym(expr, 0, op.name())?;
                let cls_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?;
                match cls_val {
                    Value::Class(Some(cls)) if host.class_is_child_of(&cls, &target_class.name) => Ok(Value::Class(Some(cls))),
                    _ => Ok(Value::Class(None)),
                }
            }

            Opcode::ObjToInterfaceCast | Opcode::CrossInterfaceCast => {
                let iface = arg_sym(expr, 0, op.name())?;
                let src = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?;
                match src.as_object() {
                    Some(id) if host.implements_interface(id, &iface.name) => {
                        Ok(Value::Interface { object: Some(id), interface_class: Some(iface.name.clone()) })
                    }
                    _ => Ok(Value::Interface { object: None, interface_class: None }),
                }
            }

            Opcode::PrimitiveCast => {
                let cast_byte = arg_u8(expr, 0, op.name())?;
                let val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, arg_expr(expr, 1, op.name())?)?;
                let cast = CastToken::from_byte(cast_byte).ok_or(VmError::UnsupportedCast(cast_byte))?;
                match cast {
                    CastToken::ObjectToBool => Ok(Value::Bool(val.as_object().is_some())),
                    CastToken::InterfaceToBool => Ok(Value::Bool(matches!(val, Value::Interface { object: Some(_), .. }))),
                    CastToken::ObjectToInterface => Ok(Value::Interface { object: val.as_object(), interface_class: None }),
                }
            }

            // --- Delegates & Multicast Delegates ---
            Opcode::InstanceDelegate => {
                // Verified against UObject::execInstanceDelegate (0x141fc2d50): `NAME_None` binds null object.
                let fn_name = arg_name(expr, 0, op.name())?;
                let bound_obj = (!fn_name.is_empty() && !fn_name.eq_ignore_ascii_case("None")).then_some(ctx_obj);
                Ok(Value::Delegate(DelegateRef { object: bound_obj, function: fn_name.to_string() }))
            }

            Opcode::BindDelegate => {
                // Verified against UObject::execBindDelegate (0x1fc2db0):
                // args: [Name(func_name), Expr(target_delegate_lval), Expr(obj_expr)].
                let fn_name = arg_name(expr, 0, op.name())?;
                let target_expr = arg_expr(expr, 1, op.name())?;
                let obj_expr = arg_expr(expr, 2, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let _ = self.eval_expr(host, frames, steps, depth, ctx_obj, func, target_expr)?;
                let target_lval = frames[depth].most_recent_lvalue.take();
                let target_obj = self.eval_expr(host, frames, steps, depth, ctx_obj, func, obj_expr)?.as_object();
                let bound = Value::Delegate(DelegateRef { object: target_obj, function: fn_name.to_string() });
                if let Some(lval) = target_lval {
                    write_lvalue(frames, host, &lval, bound.clone())?;
                }
                Ok(bound)
            }

            Opcode::AddMulticastDelegate => {
                // Verified against UObject::execAddMulticastDelegate (0x1fc24d0):
                // args: [Expr(multicast_lval), Expr(single_delegate)].
                let mc_expr = arg_expr(expr, 0, op.name())?;
                let del_expr = arg_expr(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let cur = self.eval_expr(host, frames, steps, depth, ctx_obj, func, mc_expr)?;
                let mc_lval = frames[depth].most_recent_lvalue.take();
                let del_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, del_expr)?;
                if let (Some(lval), Value::Delegate(d)) = (mc_lval, del_val)
                    && d.is_bound()
                {
                    let mut list = match cur {
                        Value::MulticastDelegate(v) => v,
                        _ => Vec::new(),
                    };
                    if !list.iter().any(|x| x.object == d.object && x.function.eq_ignore_ascii_case(&d.function)) {
                        list.push(d);
                    }
                    write_lvalue(frames, host, &lval, Value::MulticastDelegate(list))?;
                }
                Ok(Value::None)
            }

            Opcode::RemoveMulticastDelegate => {
                // Verified against UObject::execRemoveMulticastDelegate (0x1fc2560):
                // args: [Expr(multicast_lval), Expr(single_delegate)].
                let mc_expr = arg_expr(expr, 0, op.name())?;
                let del_expr = arg_expr(expr, 1, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let cur = self.eval_expr(host, frames, steps, depth, ctx_obj, func, mc_expr)?;
                let mc_lval = frames[depth].most_recent_lvalue.take();
                let del_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, del_expr)?;
                if let (Some(lval), Value::Delegate(d)) = (mc_lval, del_val) {
                    let mut list = match cur {
                        Value::MulticastDelegate(v) => v,
                        _ => Vec::new(),
                    };
                    list.retain(|x| !(x.object == d.object && x.function.eq_ignore_ascii_case(&d.function)));
                    write_lvalue(frames, host, &lval, Value::MulticastDelegate(list))?;
                }
                Ok(Value::None)
            }

            Opcode::ClearMulticastDelegate => {
                // Verified against UObject::execClearMulticastDelegate (0x1fc25f0):
                // args: [Expr(multicast_lval)].
                let mc_expr = arg_expr(expr, 0, op.name())?;
                frames[depth].most_recent_lvalue = None;
                let _ = self.eval_expr(host, frames, steps, depth, ctx_obj, func, mc_expr)?;
                if let Some(lval) = frames[depth].most_recent_lvalue.take() {
                    write_lvalue(frames, host, &lval, Value::MulticastDelegate(Vec::new()))?;
                }
                Ok(Value::None)
            }

            Opcode::CallMulticastDelegate => {
                // Verified against FCallDelegateHelper::CallMulticastDelegate (0x141fc22f0):
                // args: [Sym(signature_fn), Exprs([multicast_lval, arg0, arg1, ..., EndFunctionParms])].
                let exprs = arg_exprs(expr, 1, op.name())?;
                let Some((mc_expr, param_exprs)) = exprs.split_first() else {
                    return Ok(Value::None);
                };
                let mc_val = self.eval_expr(host, frames, steps, depth, ctx_obj, func, mc_expr)?;
                let (base_args, call_lvals) = self.eval_call_args(host, frames, steps, depth, ctx_obj, func, param_exprs, false)?;
                if let Value::MulticastDelegate(listeners) = mc_val {
                    // Snapshot invocation list and isolate per-listener call arguments just like
                    // UE4's `ProcessMulticastDelegate`; only write back mutated native lvalues.
                    for del in listeners {
                        if !del.is_bound() {
                            continue;
                        }
                        if let Some(target_obj) = del.object {
                            let Some(target) = host.resolve_function(Some(target_obj), None, &del.function) else {
                                continue;
                            };
                            let mut per_call_args = base_args.clone();
                            match target {
                                FunctionTarget::Blueprint(bp) => {
                                    let _ = self.run_frame(host, frames, steps, target_obj, &bp, &mut per_call_args, &call_lvals)?;
                                }
                                FunctionTarget::Native { class_hint, func_name } => {
                                    let _ = host.call_native(Some(target_obj), class_hint.as_deref(), &func_name, &mut per_call_args)?;
                                    self.write_back_changed_lvals(frames, host, &base_args, &per_call_args, &call_lvals)?;
                                }
                            }
                        }
                    }
                }
                Ok(Value::None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_call_args<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        frames: &mut Vec<Frame>,
        steps: &mut u64,
        depth: usize,
        _ctx_obj: ObjectId,
        func: &CompiledFunction,
        parm_exprs: &[CompiledExpr],
        strip_array_prop_meta: bool,
    ) -> Result<(Vec<Value>, Vec<Option<LValue>>), VmError> {
        let mut call_args = Vec::new();
        let mut call_lvals = Vec::new();
        // NOTE: In UE 4.5, call arguments are ALWAYS evaluated against the calling frame's `Stack.Object`
        // (`frames[depth].object`), NOT the context receiver `ctx_obj`!
        let caller_obj = frames[depth].object;
        for pe in parm_exprs {
            if pe.token == Opcode::EndFunctionParms as u8 {
                break;
            }
            // UE 4.5 `UKismetArrayLibrary` CustomThunks emit a hidden `EX_ObjectConst(UArrayProperty*)`
            // metadata argument right after every `TargetArray` argument so the C++ thunk knows element layout.
            if strip_array_prop_meta
                && pe.token == Opcode::ObjectConst as u8
                && let Some(CompiledArg::Sym(sym)) = pe.args.first()
                && sym.class_name.eq_ignore_ascii_case("ArrayProperty")
            {
                continue;
            }
            frames[depth].most_recent_lvalue = None;
            let val = self.eval_expr(host, frames, steps, depth, caller_obj, func, pe)?;
            let lval = frames[depth].most_recent_lvalue.take();
            call_args.push(val);
            call_lvals.push(lval);
        }
        Ok((call_args, call_lvals))
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_call<H: VmHost + ?Sized>(
        &self,
        host: &mut H,
        frames: &mut Vec<Frame>,
        steps: &mut u64,
        depth: usize,
        ctx_obj: ObjectId,
        func: &CompiledFunction,
        class_hint: Option<&str>,
        callee_name: &str,
        parm_exprs: &[CompiledExpr],
    ) -> Result<Value, VmError> {
        let strip_array_meta = class_hint.is_some_and(|c| c.eq_ignore_ascii_case("KismetArrayLibrary"))
            || callee_name.to_ascii_lowercase().starts_with("array_");
        let (mut call_args, call_lvals) =
            self.eval_call_args(host, frames, steps, depth, ctx_obj, func, parm_exprs, strip_array_meta)?;
        let before = call_args.clone();
        let target = host
            .resolve_function(Some(ctx_obj), class_hint, callee_name)
            .ok_or_else(|| VmError::FunctionNotFound { target: Some(ctx_obj), name: callee_name.to_string() })?;
        match target {
            FunctionTarget::Blueprint(bp) => {
                let (rv, _) = self.run_frame(host, frames, steps, ctx_obj, &bp, &mut call_args, &call_lvals)?;
                Ok(rv)
            }
            FunctionTarget::Native { class_hint, func_name } => {
                let rv = host.call_native(Some(ctx_obj), class_hint.as_deref(), &func_name, &mut call_args)?;
                // Write back any arguments mutated in place by the native thunk (out/ref params).
                self.write_back_changed_lvals(frames, host, &before, &call_args, &call_lvals)?;
                Ok(rv.unwrap_or(Value::None))
            }
        }
    }

    fn write_back_changed_lvals<H: VmHost + ?Sized>(
        &self,
        frames: &mut [Frame],
        host: &mut H,
        before: &[Value],
        after: &[Value],
        call_lvals: &[Option<LValue>],
    ) -> Result<(), VmError> {
        for ((orig, updated), lval) in before.iter().zip(after.iter()).zip(call_lvals.iter()) {
            if orig != updated
                && let Some(lv) = lval
            {
                write_lvalue(frames, host, lv, updated.clone())?;
            }
        }
        Ok(())
    }
}

fn rval_prop_default(arg: Option<&CompiledArg>) -> Value {
    match arg {
        Some(CompiledArg::Sym(sym)) if !sym.class_name.is_empty() => default_value_for_prop_class(&sym.class_name),
        _ => Value::None,
    }
}

fn build_struct_value<H: VmHost + ?Sized>(host: &H, struct_name: &str, vals: Vec<Value>) -> Value {
    if struct_name.eq_ignore_ascii_case("Vector") && vals.len() == 3 {
        return Value::Vector(Vec3::new(vals[0].as_f32(), vals[1].as_f32(), vals[2].as_f32()));
    }
    if struct_name.eq_ignore_ascii_case("Rotator") && vals.len() == 3 {
        return Value::Rotator(Rotator::new(vals[0].as_f32(), vals[1].as_f32(), vals[2].as_f32()));
    }
    if struct_name.eq_ignore_ascii_case("Quat") && vals.len() == 4 {
        return Value::Quat(Quat::new(vals[0].as_f32(), vals[1].as_f32(), vals[2].as_f32(), vals[3].as_f32()));
    }
    if struct_name.eq_ignore_ascii_case("Transform") && vals.len() == 3 {
        return Value::Transform(Transform {
            rotation: vals[0].as_quat(),
            translation: vals[1].as_vector(),
            scale3d: vals[2].as_vector(),
        });
    }
    let mut fields = BTreeMap::new();
    if let Some(defs) = host.get_struct_fields(struct_name) {
        // UE 4.5 `UObject::execStructConst` skips `UArrayProperty` fields in PropertyLink order.
        let non_array = defs.into_iter().filter(|d| !d.is_array);
        for (def, val) in non_array.zip(vals) {
            fields.insert(def.name, val);
        }
    } else {
        for (i, val) in vals.into_iter().enumerate() {
            fields.insert(format!("Field{i}"), val);
        }
    }
    Value::Struct { type_name: struct_name.to_string(), fields }
}

fn bind_local_default(frame: &mut Frame, func: &CompiledFunction, name: &str) {
    if !func.locals.is_empty() && frame.get_local(name).is_none()
        && let Some(loc) = func.locals.iter().find(|loc| loc.name.eq_ignore_ascii_case(name))
    {
        frame.set_local(&loc.name, default_value_for_prop_class(&loc.prop_class));
    }
}

fn default_value_for_prop_class(prop_class: &str) -> Value {
    if prop_class.eq_ignore_ascii_case("BoolProperty") {
        Value::Bool(false)
    } else if prop_class.eq_ignore_ascii_case("ByteProperty") {
        Value::Byte(0)
    } else if prop_class.eq_ignore_ascii_case("IntProperty")
        || prop_class.eq_ignore_ascii_case("Int8Property")
        || prop_class.eq_ignore_ascii_case("Int16Property")
        || prop_class.eq_ignore_ascii_case("UInt16Property")
        || prop_class.eq_ignore_ascii_case("UInt32Property")
    {
        Value::Int(0)
    } else if prop_class.eq_ignore_ascii_case("Int64Property") || prop_class.eq_ignore_ascii_case("UInt64Property") {
        Value::Int64(0)
    } else if prop_class.eq_ignore_ascii_case("FloatProperty") {
        Value::Float(0.0)
    } else if prop_class.eq_ignore_ascii_case("DoubleProperty") {
        Value::Double(0.0)
    } else if prop_class.eq_ignore_ascii_case("StrProperty") {
        Value::Str(String::new())
    } else if prop_class.eq_ignore_ascii_case("NameProperty") {
        Value::Name("None".into())
    } else if prop_class.eq_ignore_ascii_case("TextProperty") {
        Value::Text(FText::default())
    } else if prop_class.eq_ignore_ascii_case("ArrayProperty") {
        Value::Array(Vec::new())
    } else if prop_class.eq_ignore_ascii_case("DelegateProperty") {
        Value::Delegate(DelegateRef::default())
    } else if prop_class.eq_ignore_ascii_case("MulticastDelegateProperty") {
        Value::MulticastDelegate(Vec::new())
    } else if prop_class.eq_ignore_ascii_case("ClassProperty") {
        Value::Class(None)
    } else if prop_class.eq_ignore_ascii_case("WeakObjectProperty") {
        Value::WeakObject(None)
    } else if prop_class.eq_ignore_ascii_case("InterfaceProperty") {
        Value::Interface { object: None, interface_class: None }
    } else if prop_class.eq_ignore_ascii_case("ObjectProperty") {
        Value::Object(None)
    } else {
        Value::None
    }
}

fn arg_u8(expr: &CompiledExpr, i: usize, op: &'static str) -> Result<u8, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::U8(v)) => Ok(*v),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected U8 at arg {i}") }),
    }
}

fn arg_u16(expr: &CompiledExpr, i: usize, op: &'static str) -> Result<u16, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::U16(v)) => Ok(*v),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected U16 at arg {i}") }),
    }
}

fn arg_u32(expr: &CompiledExpr, i: usize, op: &'static str) -> Result<u32, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::U32(v)) => Ok(*v),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected U32 at arg {i}") }),
    }
}

fn arg_u64(expr: &CompiledExpr, i: usize, op: &'static str) -> Result<u64, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::U64(v)) => Ok(*v),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected U64 at arg {i}") }),
    }
}

fn arg_sym<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a SymbolRef, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Sym(s)) => Ok(s),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Sym at arg {i}") }),
    }
}

fn arg_name<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a str, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Name(s)) => Ok(s.as_str()),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Name at arg {i}") }),
    }
}

fn arg_str<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a str, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Str(s)) => Ok(s.as_str()),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Str at arg {i}") }),
    }
}

fn arg_words<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a [u32], VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Words(w)) => Ok(w.as_slice()),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Words at arg {i}") }),
    }
}

fn arg_expr<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a CompiledExpr, VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Expr(e)) => Ok(e.as_ref()),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Expr at arg {i}") }),
    }
}

fn arg_exprs<'a>(expr: &'a CompiledExpr, i: usize, op: &'static str) -> Result<&'a [CompiledExpr], VmError> {
    match expr.args.get(i) {
        Some(CompiledArg::Exprs(v)) => Ok(v.as_slice()),
        _ => Err(VmError::InvalidOperand { opcode: op, detail: format!("expected Exprs at arg {i}") }),
    }
}
