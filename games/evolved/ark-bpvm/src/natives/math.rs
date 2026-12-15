//! UE 4.5 `UKismetMathLibrary` native thunks.

use crate::host::VmError;
use crate::value::{Quat, Rotator, Transform, Value, Vec3};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "add_intint"
            | "subtract_intint"
            | "multiply_intint"
            | "divide_intint"
            | "percent_intint"
            | "less_intint"
            | "lessequal_intint"
            | "greater_intint"
            | "greaterequal_intint"
            | "equalequal_intint"
            | "notequal_intint"
            | "and_intint"
            | "or_intint"
            | "xor_intint"
            | "not_int"
            | "min"
            | "max"
            | "clamp"
            | "abs_int"
            | "signofinteger"
            | "selectint"
            | "add_floatfloat"
            | "subtract_floatfloat"
            | "multiply_floatfloat"
            | "divide_floatfloat"
            | "percent_floatfloat"
            | "multiplymultiply_floatfloat"
            | "less_floatfloat"
            | "lessequal_floatfloat"
            | "greater_floatfloat"
            | "greaterequal_floatfloat"
            | "equalequal_floatfloat"
            | "notequal_floatfloat"
            | "nearlyequal_floatfloat"
            | "abs"
            | "fmin"
            | "fmax"
            | "fclamp"
            | "lerp"
            | "maprange"
            | "maprangeclamped"
            | "maprangeunclamped"
            | "normalizetorange"
            | "selectfloat"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "degsin"
            | "degcos"
            | "degtan"
            | "degreestoradians"
            | "radianstodegrees"
            | "sqrt"
            | "square"
            | "exp"
            | "loge"
            | "log"
            | "signoffloat"
            | "round"
            | "ffloor"
            | "fceil"
            | "ftrunc"
            | "fraction"
            | "inrange_floatfloat"
            | "add_bytebyte"
            | "subtract_bytebyte"
            | "multiply_bytebyte"
            | "divide_bytebyte"
            | "percent_bytebyte"
            | "less_bytebyte"
            | "lessequal_bytebyte"
            | "greater_bytebyte"
            | "greaterequal_bytebyte"
            | "equalequal_bytebyte"
            | "notequal_bytebyte"
            | "bmin"
            | "bmax"
            | "not_prebool"
            | "booleanand"
            | "booleanor"
            | "booleanxor"
            | "booleannand"
            | "booleannor"
            | "equalequal_boolbool"
            | "notequal_boolbool"
            | "conv_inttofloat"
            | "conv_bytetofloat"
            | "conv_bytetoint"
            | "conv_inttobyte"
            | "conv_inttobool"
            | "conv_booltoint"
            | "conv_booltofloat"
            | "conv_booltobyte"
            | "conv_floattoint"
            | "conv_vectortorotator"
            | "conv_rotatortovector"
            | "conv_vectortotransform"
            | "makevector"
            | "breakvector"
            | "add_vectorvector"
            | "subtract_vectorvector"
            | "multiply_vectorfloat"
            | "multiply_vectorint"
            | "multiply_vectorvector"
            | "divide_vectorfloat"
            | "divide_vectorint"
            | "divide_vectorvector"
            | "negatevector"
            | "dot_vectorvector"
            | "cross_vectorvector"
            | "vsize"
            | "vsizesquared"
            | "vsizexy"
            | "vsizexysquared"
            | "normal"
            | "vlerp"
            | "equalequal_vectorvector"
            | "notequal_vectorvector"
            | "selectvector"
            | "makerot"
            | "makerotator"
            | "breakrot"
            | "breakrotator"
            | "equalequal_rotatorrotator"
            | "notequal_rotatorrotator"
            | "selectrotator"
            | "clampaxis"
            | "normalizeaxis"
            | "maketransform"
            | "breaktransform"
            | "transformlocation"
            | "selecttransform"
            | "equalequal_objectobject"
            | "notequal_objectobject"
            | "equalequal_classclass"
            | "notequal_classclass"
            | "equalequal_namename"
            | "notequal_namename"
            | "selectobject"
            | "selectclass"
            | "selectstring"
            | "getpi"
            | "gettau"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

pub fn call(lower_name: &str, args: &mut [Value]) -> Result<Option<Value>, VmError> {
    let v = match lower_name {
        // --- Integer arithmetic & comparisons ---
        "add_intint" => Value::Int(a(args, 0).as_i32().wrapping_add(a(args, 1).as_i32())),
        "subtract_intint" => Value::Int(a(args, 0).as_i32().wrapping_sub(a(args, 1).as_i32())),
        "multiply_intint" => Value::Int(a(args, 0).as_i32().wrapping_mul(a(args, 1).as_i32())),
        "divide_intint" => {
            let b = a(args, 1).as_i32();
            Value::Int(if b == 0 { 0 } else { a(args, 0).as_i32().wrapping_div(b) })
        }
        "percent_intint" => {
            let b = a(args, 1).as_i32();
            Value::Int(if b == 0 { 0 } else { a(args, 0).as_i32().wrapping_rem(b) })
        }
        "less_intint" => Value::Bool(a(args, 0).as_i32() < a(args, 1).as_i32()),
        "lessequal_intint" => Value::Bool(a(args, 0).as_i32() <= a(args, 1).as_i32()),
        "greater_intint" => Value::Bool(a(args, 0).as_i32() > a(args, 1).as_i32()),
        "greaterequal_intint" => Value::Bool(a(args, 0).as_i32() >= a(args, 1).as_i32()),
        "equalequal_intint" => Value::Bool(a(args, 0).as_i32() == a(args, 1).as_i32()),
        "notequal_intint" => Value::Bool(a(args, 0).as_i32() != a(args, 1).as_i32()),
        "and_intint" => Value::Int(a(args, 0).as_i32() & a(args, 1).as_i32()),
        "or_intint" => Value::Int(a(args, 0).as_i32() | a(args, 1).as_i32()),
        "xor_intint" => Value::Int(a(args, 0).as_i32() ^ a(args, 1).as_i32()),
        "not_int" => Value::Int(!a(args, 0).as_i32()),
        "min" => Value::Int(a(args, 0).as_i32().min(a(args, 1).as_i32())),
        "max" => Value::Int(a(args, 0).as_i32().max(a(args, 1).as_i32())),
        "clamp" => {
            let (val, lo, hi) = (a(args, 0).as_i32(), a(args, 1).as_i32(), a(args, 2).as_i32());
            Value::Int(val.max(lo).min(hi))
        }
        "abs_int" => Value::Int(a(args, 0).as_i32().wrapping_abs()),
        "signofinteger" => {
            let x = a(args, 0).as_i32();
            Value::Int(if x > 0 { 1 } else if x < 0 { -1 } else { 0 })
        }
        "selectint" => Value::Int(if a(args, 2).as_bool() { a(args, 0).as_i32() } else { a(args, 1).as_i32() }),

        // --- Float arithmetic, comparisons & trig ---
        "add_floatfloat" => Value::Float(a(args, 0).as_f32() + a(args, 1).as_f32()),
        "subtract_floatfloat" => Value::Float(a(args, 0).as_f32() - a(args, 1).as_f32()),
        "multiply_floatfloat" => Value::Float(a(args, 0).as_f32() * a(args, 1).as_f32()),
        "divide_floatfloat" => {
            let b = a(args, 1).as_f32();
            Value::Float(if b == 0.0 { 0.0 } else { a(args, 0).as_f32() / b })
        }
        "percent_floatfloat" => {
            let b = a(args, 1).as_f32();
            Value::Float(if b == 0.0 { 0.0 } else { a(args, 0).as_f32() % b })
        }
        "multiplymultiply_floatfloat" => Value::Float(a(args, 0).as_f32().powf(a(args, 1).as_f32())),
        "less_floatfloat" => Value::Bool(a(args, 0).as_f32() < a(args, 1).as_f32()),
        "lessequal_floatfloat" => Value::Bool(a(args, 0).as_f32() <= a(args, 1).as_f32()),
        "greater_floatfloat" => Value::Bool(a(args, 0).as_f32() > a(args, 1).as_f32()),
        "greaterequal_floatfloat" => Value::Bool(a(args, 0).as_f32() >= a(args, 1).as_f32()),
        "equalequal_floatfloat" => Value::Bool(a(args, 0).as_f32() == a(args, 1).as_f32()),
        "notequal_floatfloat" => Value::Bool(a(args, 0).as_f32() != a(args, 1).as_f32()),
        "nearlyequal_floatfloat" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-6 };
            Value::Bool((a(args, 0).as_f32() - a(args, 1).as_f32()).abs() <= tol)
        }
        "abs" => Value::Float(a(args, 0).as_f32().abs()),
        "fmin" => Value::Float(a(args, 0).as_f32().min(a(args, 1).as_f32())),
        "fmax" => Value::Float(a(args, 0).as_f32().max(a(args, 1).as_f32())),
        "fclamp" => {
            let (val, lo, hi) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32());
            Value::Float(val.max(lo).min(hi))
        }
        "lerp" => {
            let (x, y, alpha) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32());
            Value::Float(x + (y - x) * alpha)
        }
        "normalizetorange" => {
            // Verified against UKismetMathLibrary::execNormalizeToRange (@ 0x1429b9a20):
            // equal bounds return `lo`; inverted bounds (`hi < lo`) swap before normalizing.
            let (val, mut lo, mut hi) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32());
            if lo == hi {
                Value::Float(lo)
            } else {
                if hi < lo {
                    std::mem::swap(&mut lo, &mut hi);
                }
                Value::Float((val - lo) / (hi - lo))
            }
        }
        "maprange" | "maprangeunclamped" => {
            // Verified against UKismetMathLibrary::execMapRange (@ 0x1429bd000).
            let (val, in_a, in_b, out_a, out_b) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32(), a(args, 3).as_f32(), a(args, 4).as_f32());
            let pct = if (in_b - in_a) == 0.0 { 0.0 } else { (val - in_a) / (in_b - in_a) };
            Value::Float(out_a + (out_b - out_a) * pct)
        }
        "maprangeclamped" => {
            let (val, in_a, in_b, out_a, out_b) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32(), a(args, 3).as_f32(), a(args, 4).as_f32());
            let pct = if (in_b - in_a) == 0.0 { 0.0 } else { ((val - in_a) / (in_b - in_a)).clamp(0.0, 1.0) };
            Value::Float(out_a + (out_b - out_a) * pct)
        }
        "selectfloat" => Value::Float(if a(args, 2).as_bool() { a(args, 0).as_f32() } else { a(args, 1).as_f32() }),
        "sin" => Value::Float(a(args, 0).as_f32().sin()),
        "cos" => Value::Float(a(args, 0).as_f32().cos()),
        "tan" => Value::Float(a(args, 0).as_f32().tan()),
        "asin" => Value::Float(a(args, 0).as_f32().asin()),
        "acos" => Value::Float(a(args, 0).as_f32().acos()),
        "atan" => Value::Float(a(args, 0).as_f32().atan()),
        "atan2" => Value::Float(a(args, 0).as_f32().atan2(a(args, 1).as_f32())),
        "degsin" => Value::Float(a(args, 0).as_f32().to_radians().sin()),
        "degcos" => Value::Float(a(args, 0).as_f32().to_radians().cos()),
        "degtan" => Value::Float(a(args, 0).as_f32().to_radians().tan()),
        "degreestoradians" => Value::Float(a(args, 0).as_f32().to_radians()),
        "radianstodegrees" => Value::Float(a(args, 0).as_f32().to_degrees()),
        "sqrt" => Value::Float(a(args, 0).as_f32().sqrt()),
        "square" => {
            let x = a(args, 0).as_f32();
            Value::Float(x * x)
        }
        "exp" => Value::Float(a(args, 0).as_f32().exp()),
        "loge" => Value::Float(a(args, 0).as_f32().ln()),
        "log" => Value::Float(a(args, 0).as_f32().log(a(args, 1).as_f32())),
        "signoffloat" => {
            let x = a(args, 0).as_f32();
            Value::Float(if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 })
        }
        // Verified against UKismetMathLibrary::execRound (@ 0x1429b4dd0) / FMath::RoundToInt:
        // rounds half toward +infinity (`floor(x + 0.5)`, so `-0.5 -> 0`, `-1.5 -> -1`).
        "round" => Value::Int((a(args, 0).as_f32() + 0.5).floor() as i32),
        "ffloor" => Value::Int(a(args, 0).as_f32().floor() as i32),
        "fceil" => Value::Int(a(args, 0).as_f32().ceil() as i32),
        "ftrunc" => Value::Int(a(args, 0).as_f32().trunc() as i32),
        "fraction" => Value::Float(a(args, 0).as_f32().fract()),
        "inrange_floatfloat" => {
            let (val, lo, hi) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32());
            let inc_min = args.get(3).is_none_or(Value::as_bool);
            let inc_max = args.get(4).is_none_or(Value::as_bool);
            let ok_lo = if inc_min { val >= lo } else { val > lo };
            let ok_hi = if inc_max { val <= hi } else { val < hi };
            Value::Bool(ok_lo && ok_hi)
        }
        "getpi" => Value::Float(std::f32::consts::PI),
        "gettau" => Value::Float(std::f32::consts::TAU),

        // --- Byte arithmetic & comparisons ---
        "add_bytebyte" => Value::Byte(a(args, 0).as_u8().wrapping_add(a(args, 1).as_u8())),
        "subtract_bytebyte" => Value::Byte(a(args, 0).as_u8().wrapping_sub(a(args, 1).as_u8())),
        "multiply_bytebyte" => Value::Byte(a(args, 0).as_u8().wrapping_mul(a(args, 1).as_u8())),
        "divide_bytebyte" => {
            let b = a(args, 1).as_u8();
            Value::Byte(a(args, 0).as_u8().checked_div(b).unwrap_or(0))
        }
        "percent_bytebyte" => {
            let b = a(args, 1).as_u8();
            Value::Byte(a(args, 0).as_u8().checked_rem(b).unwrap_or(0))
        }
        "less_bytebyte" => Value::Bool(a(args, 0).as_u8() < a(args, 1).as_u8()),
        "lessequal_bytebyte" => Value::Bool(a(args, 0).as_u8() <= a(args, 1).as_u8()),
        "greater_bytebyte" => Value::Bool(a(args, 0).as_u8() > a(args, 1).as_u8()),
        "greaterequal_bytebyte" => Value::Bool(a(args, 0).as_u8() >= a(args, 1).as_u8()),
        "equalequal_bytebyte" => Value::Bool(a(args, 0).as_u8() == a(args, 1).as_u8()),
        "notequal_bytebyte" => Value::Bool(a(args, 0).as_u8() != a(args, 1).as_u8()),
        "bmin" => Value::Byte(a(args, 0).as_u8().min(a(args, 1).as_u8())),
        "bmax" => Value::Byte(a(args, 0).as_u8().max(a(args, 1).as_u8())),

        // --- Boolean ---
        "not_prebool" => Value::Bool(!a(args, 0).as_bool()),
        "booleanand" => Value::Bool(a(args, 0).as_bool() && a(args, 1).as_bool()),
        "booleanor" => Value::Bool(a(args, 0).as_bool() || a(args, 1).as_bool()),
        "booleanxor" => Value::Bool(a(args, 0).as_bool() ^ a(args, 1).as_bool()),
        "booleannand" => Value::Bool(!(a(args, 0).as_bool() && a(args, 1).as_bool())),
        "booleannor" => Value::Bool(!(a(args, 0).as_bool() || a(args, 1).as_bool())),
        "equalequal_boolbool" => Value::Bool(a(args, 0).as_bool() == a(args, 1).as_bool()),
        "notequal_boolbool" => Value::Bool(a(args, 0).as_bool() != a(args, 1).as_bool()),

        // --- Primitive conversions ---
        "conv_inttofloat" => Value::Float(a(args, 0).as_i32() as f32),
        "conv_bytetofloat" => Value::Float(f32::from(a(args, 0).as_u8())),
        "conv_bytetoint" => Value::Int(i32::from(a(args, 0).as_u8())),
        "conv_inttobyte" => Value::Byte(a(args, 0).as_i32() as u8),
        "conv_inttobool" => Value::Bool(a(args, 0).as_i32() != 0),
        "conv_booltoint" => Value::Int(i32::from(a(args, 0).as_bool())),
        "conv_booltofloat" => Value::Float(if a(args, 0).as_bool() { 1.0 } else { 0.0 }),
        "conv_booltobyte" => Value::Byte(u8::from(a(args, 0).as_bool())),
        "conv_floattoint" => Value::Int(a(args, 0).as_f32() as i32),
        "conv_vectortotransform" => Value::Transform(Transform { rotation: Quat::IDENTITY, translation: a(args, 0).as_vector(), scale3d: Vec3::ONE }),
        "conv_rotatortovector" => {
            let r = a(args, 0).as_rotator();
            let (sp, cp) = r.pitch.to_radians().sin_cos();
            let (sy, cy) = r.yaw.to_radians().sin_cos();
            Value::Vector(Vec3::new(cp * cy, cp * sy, sp))
        }
        "conv_vectortorotator" => {
            let v = a(args, 0).as_vector();
            let yaw = v.y.atan2(v.x).to_degrees();
            let pitch = v.z.atan2((v.x * v.x + v.y * v.y).sqrt()).to_degrees();
            Value::Rotator(Rotator::new(pitch, yaw, 0.0))
        }

        // --- Vector ---
        "makevector" => Value::Vector(Vec3::new(a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32())),
        "breakvector" => {
            let v = a(args, 0).as_vector();
            if args.len() > 1 {
                args[1] = Value::Float(v.x);
            }
            if args.len() > 2 {
                args[2] = Value::Float(v.y);
            }
            if args.len() > 3 {
                args[3] = Value::Float(v.z);
            }
            Value::None
        }
        "add_vectorvector" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Value::Vector(Vec3::new(u.x + v.x, u.y + v.y, u.z + v.z))
        }
        "subtract_vectorvector" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Value::Vector(Vec3::new(u.x - v.x, u.y - v.y, u.z - v.z))
        }
        "multiply_vectorfloat" => {
            let (u, s) = (a(args, 0).as_vector(), a(args, 1).as_f32());
            Value::Vector(Vec3::new(u.x * s, u.y * s, u.z * s))
        }
        "multiply_vectorint" => {
            let (u, s) = (a(args, 0).as_vector(), a(args, 1).as_i32() as f32);
            Value::Vector(Vec3::new(u.x * s, u.y * s, u.z * s))
        }
        "multiply_vectorvector" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Value::Vector(Vec3::new(u.x * v.x, u.y * v.y, u.z * v.z))
        }
        "divide_vectorfloat" => {
            let (u, s) = (a(args, 0).as_vector(), a(args, 1).as_f32());
            Value::Vector(if s == 0.0 { Vec3::ZERO } else { Vec3::new(u.x / s, u.y / s, u.z / s) })
        }
        "divide_vectorint" => {
            let (u, s) = (a(args, 0).as_vector(), a(args, 1).as_i32() as f32);
            Value::Vector(if s == 0.0 { Vec3::ZERO } else { Vec3::new(u.x / s, u.y / s, u.z / s) })
        }
        "divide_vectorvector" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            let d = |n: f32, d: f32| if d == 0.0 { 0.0 } else { n / d };
            Value::Vector(Vec3::new(d(u.x, v.x), d(u.y, v.y), d(u.z, v.z)))
        }
        "negatevector" => {
            let u = a(args, 0).as_vector();
            Value::Vector(Vec3::new(-u.x, -u.y, -u.z))
        }
        "dot_vectorvector" => Value::Float(a(args, 0).as_vector().dot(a(args, 1).as_vector())),
        "cross_vectorvector" => Value::Vector(a(args, 0).as_vector().cross(a(args, 1).as_vector())),
        "vsize" => Value::Float(a(args, 0).as_vector().len()),
        "vsizesquared" => Value::Float(a(args, 0).as_vector().len_sq()),
        "vsizexy" => {
            let u = a(args, 0).as_vector();
            Value::Float((u.x * u.x + u.y * u.y).sqrt())
        }
        "vsizexysquared" => {
            let u = a(args, 0).as_vector();
            Value::Float(u.x * u.x + u.y * u.y)
        }
        "normal" => Value::Vector(a(args, 0).as_vector().normalized(1e-8)),
        "vlerp" => {
            let (u, v, t) = (a(args, 0).as_vector(), a(args, 1).as_vector(), a(args, 2).as_f32());
            Value::Vector(Vec3::new(u.x + (v.x - u.x) * t, u.y + (v.y - u.y) * t, u.z + (v.z - u.z) * t))
        }
        "equalequal_vectorvector" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Value::Bool((u.x - v.x).abs() <= tol && (u.y - v.y).abs() <= tol && (u.z - v.z).abs() <= tol)
        }
        "notequal_vectorvector" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Value::Bool((u.x - v.x).abs() > tol || (u.y - v.y).abs() > tol || (u.z - v.z).abs() > tol)
        }
        "selectvector" => Value::Vector(if a(args, 2).as_bool() { a(args, 0).as_vector() } else { a(args, 1).as_vector() }),

        // --- Rotator ---
        // Verified against UE 4.5 ASE `UKismetMathLibrary::execMakeRot` (@ 0x1429bd470) and
        // `execBreakRot` (@ 0x1429cb0e0): both use `(Pitch, Yaw, Roll)` parameter order.
        "makerot" | "makerotator" => Value::Rotator(Rotator::new(a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32())),
        "breakrot" | "breakrotator" => {
            let r = a(args, 0).as_rotator();
            if args.len() > 1 {
                args[1] = Value::Float(r.pitch);
            }
            if args.len() > 2 {
                args[2] = Value::Float(r.yaw);
            }
            if args.len() > 3 {
                args[3] = Value::Float(r.roll);
            }
            Value::None
        }
        "equalequal_rotatorrotator" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            let (u, v) = (a(args, 0).as_rotator(), a(args, 1).as_rotator());
            Value::Bool((u.pitch - v.pitch).abs() <= tol && (u.yaw - v.yaw).abs() <= tol && (u.roll - v.roll).abs() <= tol)
        }
        "notequal_rotatorrotator" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            let (u, v) = (a(args, 0).as_rotator(), a(args, 1).as_rotator());
            Value::Bool((u.pitch - v.pitch).abs() > tol || (u.yaw - v.yaw).abs() > tol || (u.roll - v.roll).abs() > tol)
        }
        "selectrotator" => Value::Rotator(if a(args, 2).as_bool() { a(args, 0).as_rotator() } else { a(args, 1).as_rotator() }),
        "clampaxis" => {
            let mut ang = a(args, 0).as_f32() % 360.0;
            if ang < 0.0 {
                ang += 360.0;
            }
            Value::Float(ang)
        }
        "normalizeaxis" => {
            let mut ang = a(args, 0).as_f32() % 360.0;
            if ang < 0.0 {
                ang += 360.0;
            }
            if ang > 180.0 {
                ang -= 360.0;
            }
            Value::Float(ang)
        }

        // --- Transform ---
        "maketransform" => {
            let loc = a(args, 0).as_vector();
            let rot = a(args, 1).as_rotator();
            let scale = if args.len() >= 3 { a(args, 2).as_vector() } else { Vec3::ONE };
            Value::Transform(Transform { rotation: rotator_to_quat(rot), translation: loc, scale3d: scale })
        }
        "breaktransform" => {
            let t = a(args, 0).as_transform();
            if args.len() > 1 {
                args[1] = Value::Vector(t.translation);
            }
            if args.len() > 2 {
                args[2] = Value::Rotator(quat_to_rotator(t.rotation));
            }
            if args.len() > 3 {
                args[3] = Value::Vector(t.scale3d);
            }
            Value::None
        }
        "transformlocation" => Value::Vector(a(args, 0).as_transform().transform_position(a(args, 1).as_vector())),
        "selecttransform" => Value::Transform(if a(args, 2).as_bool() { a(args, 0).as_transform() } else { a(args, 1).as_transform() }),

        // --- Object / Class / Name / String select & eq ---
        "equalequal_objectobject" => Value::Bool(a(args, 0).as_object() == a(args, 1).as_object()),
        "notequal_objectobject" => Value::Bool(a(args, 0).as_object() != a(args, 1).as_object()),
        "equalequal_classclass" => Value::Bool(a(args, 0).ue_eq(&a(args, 1))),
        "notequal_classclass" => Value::Bool(!a(args, 0).ue_eq(&a(args, 1))),
        "equalequal_namename" => Value::Bool(a(args, 0).as_str_value().eq_ignore_ascii_case(&a(args, 1).as_str_value())),
        "notequal_namename" => Value::Bool(!a(args, 0).as_str_value().eq_ignore_ascii_case(&a(args, 1).as_str_value())),
        "selectobject" | "selectclass" | "selectstring" => {
            if a(args, 2).as_bool() { a(args, 0) } else { a(args, 1) }
        }

        _ => return Ok(None),
    };
    Ok(Some(v))
}

fn rotator_to_quat(r: Rotator) -> Quat {
    let (sp, cp) = (r.pitch.to_radians() * 0.5).sin_cos();
    let (sy, cy) = (r.yaw.to_radians() * 0.5).sin_cos();
    let (sr, cr) = (r.roll.to_radians() * 0.5).sin_cos();
    Quat::new(
        cr * sp * sy - sr * cp * cy,
        -cr * sp * cy - sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    )
}

fn quat_to_rotator(q: Quat) -> Rotator {
    let sinp = (2.0 * (q.w * q.y - q.z * q.x)).clamp(-1.0, 1.0);
    let pitch = sinp.asin().to_degrees();
    let yaw = (2.0 * (q.w * q.z + q.x * q.y)).atan2(1.0 - 2.0 * (q.y * q.y + q.z * q.z)).to_degrees();
    let roll = (2.0 * (q.w * q.x + q.y * q.z)).atan2(1.0 - 2.0 * (q.x * q.x + q.y * q.y)).to_degrees();
    Rotator::new(pitch, yaw, roll)
}
