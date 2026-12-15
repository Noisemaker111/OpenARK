//! Extended UE 4.5 math, double, vector2D, rotator, linear color, interpolation, random,
//! curve, text formatting, input key, and node helper thunks (`UKismetMathLibrary` extensions,
//! `UKismetTextLibrary`, `UKismetInputLibrary`, `UKismetNodeHelperLibrary`, `UCurveFloat`).

use crate::host::ArkNativeHost;
use ark_bpvm::{FText, ObjectId, Quat, Rotator, Transform, Value, Vec3, VmError};
use std::collections::BTreeMap;

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // Random (deterministic via ArkNativeHost::rng)
        "randomfloat"
            | "randomfloatinrange"
            | "randominteger"
            | "randomintegerinrange"
            | "randombool"
            | "randomboolwithweight"
            | "randomunitvector"
            | "randomunitvectorincone"
            | "randomrotator"
            // Double arithmetic, comparisons & conversions
            | "add_doubledouble"
            | "add_doublefloat"
            | "subtract_doubledouble"
            | "subtract_doublefloat"
            | "multiply_doubledouble"
            | "multiply_doublefloat"
            | "divide_doubledouble"
            | "less_doubledouble"
            | "lessequal_doubledouble"
            | "greater_doubledouble"
            | "greaterequal_doubledouble"
            | "equalequal_doubledouble"
            | "notequal_doubledouble"
            | "nearlyequal_doubledouble"
            | "conv_doubletofloat"
            | "conv_floattodouble"
            | "conv_inttodouble"
            | "conv_doubletoint"
            | "conv_doubletostring"
            // Array min/max/shuffle & string character helpers
            | "maxofintarray"
            | "minofintarray"
            | "maxoffloatarray"
            | "minoffloatarray"
            | "array_shuffle"
            | "setarraypropertybyname"
            | "getcharacterasnumber"
            | "getcharacterarrayfromstring"
            // Mixed arithmetic & range helpers
            | "multiplymultiply_intint"
            | "multiply_intfloat"
            | "divide_intfloat"
            | "maprange"
            | "fmod"
            | "finterp_to"
            | "finterpto"
            | "finterpto_constant"
            | "vinterpto"
            | "vinterpto_constant"
            | "rinterpto"
            | "rinterpto_constant"
            | "cinterpto"
            | "ease"
            | "fwrap"
            | "grid_snap"
            | "gridsnap_float"
            | "nearlyequal_vectorvector"
            | "inrange_intint"
            // Vector2D
            | "makevector2d"
            | "breakvector2d"
            | "conv_vectortovector2d"
            | "conv_vector2dtovector"
            | "vsize2d"
            | "vsize2dsquared"
            | "add_vector2dvector2d"
            | "subtract_vector2dvector2d"
            | "multiply_vector2dfloat"
            | "multiply_vector2dvector2d"
            | "divide_vector2dfloat"
            | "normal2d"
            | "dot_vector2dvector2d"
            | "equalequal_vector2dvector2d"
            | "notequal_vector2dvector2d"
            // Vector / Rotator / Transform extensions
            | "getforwardvector"
            | "getrightvector"
            | "getupvector"
            | "getaxes"
            | "findlookatrotation"
            | "makerotfromx"
            | "makerotfromy"
            | "makerotfromz"
            | "makerotfromxy"
            | "makerotfromxz"
            | "makerotfromyx"
            | "makerotfromyz"
            | "makerotfromzx"
            | "makerotfromzy"
            | "composerotators"
            | "negaterotator"
            | "normalizeddeltarotator"
            | "rlerp"
            | "rotateangleaxis"
            | "greatergreater_vectorrotator"
            | "lessless_vectorrotator"
            | "projectvectorontoplane"
            | "projectvectorontovector"
            | "mirrorvectorbynormal"
            | "getreflectionvector"
            | "conv_floattovector"
            | "conv_inttovector"
            | "vector_distance"
            | "vector_distancesquared"
            | "vector_distance2d"
            | "vector_distance2dsquared"
            | "vector_normalizesafe"
            | "vector_clampsize"
            | "vector_clampsizemax"
            | "vector_isnearlyzero"
            | "getdirectionunitvector"
            | "inversetransformlocation"
            | "transformdirection"
            | "inversetransformdirection"
            | "composetransforms"
            | "inverttransform"
            | "tlerp"
            // Color / LinearColor
            | "makecolor"
            | "breakcolor"
            | "selectcolor"
            | "linearcolorlerp"
            | "linearcolorlerpusinghsv"
            | "conv_linearcolortocolor"
            | "conv_colortolinearcolor"
            | "conv_vectortolinearcolor"
            | "conv_linearcolortovector"
            | "hsvtorgb"
            | "rgbtohsv"
            | "multiply_linearcolorfloat"
            | "multiply_linearcolorlinearcolor"
            | "add_linearcolorlinearcolor"
            | "subtract_linearcolorlinearcolor"
            | "equalequal_linearcolorlinearcolor"
            | "notequal_linearcolorlinearcolor"
            // Curve evaluation
            | "getfloatvalue"
            | "getvectorvalue"
            // KismetTextLibrary extensions
            | "format"
            | "conv_bytetotext"
            | "conv_booltotext"
            | "conv_vectortotext"
            | "conv_rotatortotext"
            | "conv_objecttotext"
            | "texttoupper"
            | "texttolower"
            | "texttrimpreceding"
            | "texttrimtrailing"
            | "texttrimprecedingandtrailing"
            | "findtextinlocalizationtable"
            // KismetInputLibrary & KismetNodeHelperLibrary
            | "equalequal_keykey"
            | "notequal_keykey"
            | "getkey"
            | "key_isvalid"
            | "getvalidindex"
            | "getenumeratorvaluefromindex"
            | "getenumeratorname"
            | "getenumeratoruserfriendlyname"
            // Additional bitwise / shift / date-time / misc math
            | "not_preint"
            | "selectname"
            | "selectcolor_internal"
            | "degasin"
            | "degacos"
            | "degatan"
            | "degatan2"
            | "hypot"
            | "utcnow"
            | "now"
            | "timespanfromseconds"
            | "fromseconds"
            | "astimespan_timespan"
            | "gettotalseconds"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

pub fn make_vector2d(x: f32, y: f32) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("X".into(), Value::Float(x));
    fields.insert("Y".into(), Value::Float(y));
    Value::Struct { type_name: "Vector2D".into(), fields }
}

pub fn as_vector2d(v: &Value) -> (f32, f32) {
    match v {
        Value::Vector(vec) => (vec.x, vec.y),
        Value::Struct { .. } => (v.get_struct_field("X").as_f32(), v.get_struct_field("Y").as_f32()),
        _ => (0.0, 0.0),
    }
}

pub fn make_linear_color(r: f32, g: f32, b: f32, alpha: f32) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("R".into(), Value::Float(r));
    fields.insert("G".into(), Value::Float(g));
    fields.insert("B".into(), Value::Float(b));
    fields.insert("A".into(), Value::Float(alpha));
    Value::Struct { type_name: "LinearColor".into(), fields }
}

pub fn as_linear_color(v: &Value) -> (f32, f32, f32, f32) {
    match v {
        Value::Vector(vec) => (vec.x, vec.y, vec.z, 1.0),
        Value::Struct { .. } => (
            v.get_struct_field("R").as_f32(),
            v.get_struct_field("G").as_f32(),
            v.get_struct_field("B").as_f32(),
            if matches!(v.get_struct_field("A"), Value::None) {
                1.0
            } else {
                v.get_struct_field("A").as_f32()
            },
        ),
        _ => (0.0, 0.0, 0.0, 1.0),
    }
}

pub fn make_color_u8(r: u8, g: u8, b: u8, alpha: u8) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("B".into(), Value::Byte(b));
    fields.insert("G".into(), Value::Byte(g));
    fields.insert("R".into(), Value::Byte(r));
    fields.insert("A".into(), Value::Byte(alpha));
    Value::Struct { type_name: "Color".into(), fields }
}

/// UE4 `FRotationMatrix(Rot)` basis vectors: `(Forward X, Right Y, Up Z)`.
pub fn rotator_axes(r: Rotator) -> (Vec3, Vec3, Vec3) {
    let (sp, cp) = r.pitch.to_radians().sin_cos();
    let (sy, cy) = r.yaw.to_radians().sin_cos();
    let (sr, cr) = r.roll.to_radians().sin_cos();

    let forward = Vec3::new(cp * cy, cp * sy, sp);
    let right = Vec3::new(sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp);
    let up = Vec3::new(-(cr * sp * cy + sr * sy), cy * sr - cr * sp * sy, cr * cp);
    (forward, right, up)
}

pub fn rotator_to_quat(r: Rotator) -> Quat {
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

/// Converts a UE4 `FQuat` to `FRotator` matching `FQuat::Rotator` (`0x141ef41e0`).
pub fn quat_to_rotator(q: Quat) -> Rotator {
    let singularity_test = q.x * q.z - q.y * q.w;
    let yaw_y = 2.0 * (q.w * q.z + q.x * q.y);
    let yaw_x = 1.0 - 2.0 * (q.y * q.y + q.z * q.z);
    const SINGULARITY_THRESHOLD: f32 = 0.499_999_5;

    let (pitch, yaw, roll) = if singularity_test < -SINGULARITY_THRESHOLD {
        let yaw = yaw_y.atan2(yaw_x).to_degrees();
        let roll = normalize_axis(-yaw - (2.0 * q.x.atan2(q.w).to_degrees()));
        (-90.0, yaw, roll)
    } else if singularity_test > SINGULARITY_THRESHOLD {
        let yaw = yaw_y.atan2(yaw_x).to_degrees();
        let roll = normalize_axis(yaw - (2.0 * q.x.atan2(q.w).to_degrees()));
        (90.0, yaw, roll)
    } else {
        let pitch = (2.0 * singularity_test).clamp(-1.0, 1.0).asin().to_degrees();
        let yaw = yaw_y.atan2(yaw_x).to_degrees();
        let roll = (-2.0 * (q.w * q.x + q.y * q.z))
            .atan2(1.0 - 2.0 * (q.x * q.x + q.y * q.y))
            .to_degrees();
        (pitch, yaw, roll)
    };
    Rotator::new(pitch, yaw, roll)
}

pub fn normalize_axis(mut angle: f32) -> f32 {
    angle %= 360.0;
    if angle < 0.0 {
        angle += 360.0;
    }
    if angle > 180.0 {
        angle -= 360.0;
    }
    angle
}

pub fn rotate_vector_by_rotator(v: Vec3, r: Rotator) -> Vec3 {
    let (fwd, right, up) = rotator_axes(r);
    Vec3::new(
        fwd.x * v.x + right.x * v.y + up.x * v.z,
        fwd.y * v.x + right.y * v.y + up.y * v.z,
        fwd.z * v.x + right.z * v.y + up.z * v.z,
    )
}

pub fn unrotate_vector_by_rotator(v: Vec3, r: Rotator) -> Vec3 {
    let (fwd, right, up) = rotator_axes(r);
    Vec3::new(v.dot(fwd), v.dot(right), v.dot(up))
}

fn quat_mul(a: Quat, b: Quat) -> Quat {
    Quat::new(
        a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
    )
}

fn quat_inverse(q: Quat) -> Quat {
    let n2 = q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w;
    if n2 > 1e-12 {
        let inv = n2.recip();
        Quat::new(-q.x * inv, -q.y * inv, -q.z * inv, q.w * inv)
    } else {
        Quat::IDENTITY
    }
}

fn finterp_to(current: f32, target: f32, dt: f32, speed: f32) -> f32 {
    if speed <= 0.0 {
        return target;
    }
    let dist = target - current;
    if dist * dist < 1e-8 {
        return target;
    }
    current + dist * (dt * speed).clamp(0.0, 1.0)
}

fn finterp_constant(current: f32, target: f32, dt: f32, speed: f32) -> f32 {
    let dist = target - current;
    if dist * dist < 1e-8 {
        return target;
    }
    let step = speed * dt;
    current + dist.clamp(-step, step)
}

fn vec_to_rotator(v: Vec3) -> Rotator {
    let yaw = v.y.atan2(v.x).to_degrees();
    let pitch = v.z.atan2((v.x * v.x + v.y * v.y).sqrt()).to_degrees();
    Rotator::new(pitch, yaw, 0.0)
}

fn format_text_template(fmt: &str, args_val: &Value) -> String {
    let mut out = fmt.to_string();
    match args_val {
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                if let Value::Struct { .. } = item {
                    let arg_name = item.get_struct_field("ArgumentName").as_str_value();
                    let arg_val = resolve_format_arg_value(item);
                    if !arg_name.is_empty() {
                        out = out.replace(&format!("{{{arg_name}}}"), &arg_val);
                    }
                    out = out.replace(&format!("{{{idx}}}"), &arg_val);
                } else {
                    out = out.replace(&format!("{{{idx}}}"), &item.as_str_value());
                }
            }
        }
        other => {
            out = out.replace("{0}", &other.as_str_value());
        }
    }
    out
}

fn resolve_format_arg_value(item: &Value) -> String {
    let ty = item.get_struct_field("ArgumentValueType").as_u8();
    match ty {
        0 => item.get_struct_field("ArgumentValueInt").as_i32().to_string(),
        1 => (item.get_struct_field("ArgumentValueInt").as_i32() as u32).to_string(),
        2 => format!("{}", item.get_struct_field("ArgumentValueFloat").as_f32()),
        3 => format!("{}", item.get_struct_field("ArgumentValueDouble").as_f64()),
        4 => item.get_struct_field("ArgumentValue").as_str_value(),
        _ => {
            let v = item.get_struct_field("ArgumentValue");
            if !matches!(v, Value::None) {
                v.as_str_value()
            } else {
                item.get_struct_field("ArgumentValueInt").as_str_value()
            }
        }
    }
}

pub fn call(
    host: &mut ArkNativeHost,
    target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        // --- Random ---
        "randomfloat" => Some(Value::Float(host.rng.next_f32())),
        "randomfloatinrange" => {
            let lo = a(args, 0).as_f32();
            let hi = a(args, 1).as_f32();
            Some(Value::Float(lo + (hi - lo) * host.rng.next_f32()))
        }
        "randominteger" => {
            let max = a(args, 0).as_i32();
            let r = if max <= 0 { 0 } else { host.rng.range_i32(0, max - 1) };
            Some(Value::Int(r))
        }
        "randomintegerinrange" => {
            let lo = a(args, 0).as_i32();
            let hi = a(args, 1).as_i32();
            Some(Value::Int(host.rng.range_i32(lo, hi)))
        }
        "randombool" => Some(Value::Bool((host.rng.next_u32() & 1) != 0)),
        "randomboolwithweight" => {
            let w = a(args, 0).as_f32().clamp(0.0, 1.0);
            Some(Value::Bool(host.rng.next_f32() < w))
        }
        "randomunitvector" => {
            let theta = host.rng.next_f32() * std::f32::consts::TAU;
            let z = host.rng.next_f32() * 2.0 - 1.0;
            let r = (1.0 - z * z).max(0.0).sqrt();
            Some(Value::Vector(Vec3::new(r * theta.cos(), r * theta.sin(), z)))
        }
        "randomunitvectorincone" => {
            let dir = a(args, 0).as_vector().normalized(1e-6);
            let half_angle = a(args, 1).as_f32();
            let jitter = (host.rng.next_f32() - 0.5) * half_angle.min(0.5);
            let out = Vec3::new(dir.x + jitter, dir.y - jitter, dir.z).normalized(1e-6);
            Some(Value::Vector(if out.len_sq() > 0.0 { out } else { Vec3::new(1.0, 0.0, 0.0) }))
        }
        "randomrotator" => {
            let roll = if a(args, 0).as_bool() { host.rng.next_f32() * 360.0 } else { 0.0 };
            Some(Value::Rotator(Rotator::new(
                host.rng.next_f32() * 360.0,
                host.rng.next_f32() * 360.0,
                roll,
            )))
        }

        // --- Double arithmetic, comparisons & conversions ---
        "add_doubledouble" | "add_doublefloat" => Some(Value::Double(a(args, 0).as_f64() + a(args, 1).as_f64())),
        "subtract_doubledouble" | "subtract_doublefloat" => Some(Value::Double(a(args, 0).as_f64() - a(args, 1).as_f64())),
        "multiply_doubledouble" | "multiply_doublefloat" => Some(Value::Double(a(args, 0).as_f64() * a(args, 1).as_f64())),
        "divide_doubledouble" => {
            let d = a(args, 1).as_f64();
            Some(Value::Double(if d == 0.0 { 0.0 } else { a(args, 0).as_f64() / d }))
        }
        "less_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() < a(args, 1).as_f64())),
        "lessequal_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() <= a(args, 1).as_f64())),
        "greater_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() > a(args, 1).as_f64())),
        "greaterequal_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() >= a(args, 1).as_f64())),
        "equalequal_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() == a(args, 1).as_f64())),
        "notequal_doubledouble" => Some(Value::Bool(a(args, 0).as_f64() != a(args, 1).as_f64())),
        "nearlyequal_doubledouble" => {
            // UKismetMathLibrary::execNearlyEqual_DoubleDouble @ 0x1429ba670
            let tol = args.get(2).map_or(1e-4, Value::as_f64);
            Some(Value::Bool((a(args, 0).as_f64() - a(args, 1).as_f64()).abs() < tol))
        }
        "conv_doubletofloat" => Some(Value::Float(a(args, 0).as_f64() as f32)),
        "conv_floattodouble" | "conv_inttodouble" => Some(Value::Double(a(args, 0).as_f64())),
        "conv_doubletoint" => Some(Value::Int(a(args, 0).as_f64() as i32)),
        "conv_doubletostring" => {
            // UKismetStringLibrary::Conv_DoubleToString @ 0x1425b1f30
            Some(Value::Str(format!("{}", a(args, 0).as_f64())))
        }
        "maxofintarray" => {
            // UKismetMathLibrary::execMaxOfIntArray @ 0x1429bc920
            let (idx, val) = match args.first() {
                Some(Value::Array(items)) if !items.is_empty() => {
                    let mut best_i = 0i32;
                    let mut best_v = items[0].as_i32();
                    for (i, it) in items.iter().enumerate().skip(1) {
                        let v = it.as_i32();
                        if v > best_v {
                            best_v = v;
                            best_i = i as i32;
                        }
                    }
                    (best_i, best_v)
                }
                _ => (-1, 0),
            };
            if args.len() > 1 {
                args[1] = Value::Int(idx);
            }
            if args.len() > 2 {
                args[2] = Value::Int(val);
            }
            None
        }
        "minofintarray" => {
            // UKismetMathLibrary::execMinOfIntArray @ 0x1429bbe10
            let (idx, val) = match args.first() {
                Some(Value::Array(items)) if !items.is_empty() => {
                    let mut best_i = 0i32;
                    let mut best_v = items[0].as_i32();
                    for (i, it) in items.iter().enumerate().skip(1) {
                        let v = it.as_i32();
                        if v < best_v {
                            best_v = v;
                            best_i = i as i32;
                        }
                    }
                    (best_i, best_v)
                }
                _ => (-1, 0),
            };
            if args.len() > 1 {
                args[1] = Value::Int(idx);
            }
            if args.len() > 2 {
                args[2] = Value::Int(val);
            }
            None
        }
        "maxoffloatarray" => {
            // UKismetMathLibrary::MaxOfFloatArray @ 0x1425ad260
            let (idx, val) = match args.first() {
                Some(Value::Array(items)) if !items.is_empty() => {
                    let mut best_i = 0i32;
                    let mut best_v = items[0].as_f32();
                    for (i, it) in items.iter().enumerate().skip(1) {
                        let v = it.as_f32();
                        if v > best_v {
                            best_v = v;
                            best_i = i as i32;
                        }
                    }
                    (best_i, best_v)
                }
                _ => (-1, 0.0),
            };
            if args.len() > 1 {
                args[1] = Value::Int(idx);
            }
            if args.len() > 2 {
                args[2] = Value::Float(val);
            }
            None
        }
        "minoffloatarray" => {
            // UKismetMathLibrary::MinOfFloatArray @ 0x1425ad350
            let (idx, val) = match args.first() {
                Some(Value::Array(items)) if !items.is_empty() => {
                    let mut best_i = 0i32;
                    let mut best_v = items[0].as_f32();
                    for (i, it) in items.iter().enumerate().skip(1) {
                        let v = it.as_f32();
                        if v < best_v {
                            best_v = v;
                            best_i = i as i32;
                        }
                    }
                    (best_i, best_v)
                }
                _ => (-1, 0.0),
            };
            if args.len() > 1 {
                args[1] = Value::Int(idx);
            }
            if args.len() > 2 {
                args[2] = Value::Float(val);
            }
            None
        }
        "array_shuffle" => {
            // UKismetArrayLibrary::execArray_Shuffle @ 0x1429ab350 (Fisher-Yates)
            if let Some(Value::Array(items)) = args.first_mut() {
                let n = items.len();
                if n > 1 {
                    for i in 0..n {
                        let j = host.rng.range_i32(0, (n - 1) as i32) as usize;
                        items.swap(i, j);
                    }
                }
            }
            None
        }
        "setarraypropertybyname" => {
            // UKismetArrayLibrary::execSetArrayPropertyByName @ 0x1429acff0
            use ark_bpvm::VmHost;
            if let Some(obj) = a(args, 0).as_object() {
                let prop = a(args, 1).as_str_value();
                let val = a(args, 2);
                let _ = host.set_property(obj, &prop, val);
            }
            None
        }
        "getcharacterasnumber" => {
            // UKismetStringLibrary::execGetCharacterAsNumber @ 0x1429d35e0
            let s = a(args, 0).as_str_value();
            let idx = a(args, 1).as_i32();
            let code = if idx >= 0 {
                s.encode_utf16().nth(idx as usize).map_or(0, i32::from)
            } else {
                0
            };
            Some(Value::Int(code))
        }
        "getcharacterarrayfromstring" => {
            // UKismetStringLibrary::GetCharacterArrayFromString @ 0x1425b4350
            let s = a(args, 0).as_str_value();
            let chars: Vec<Value> = s.chars().map(|c| Value::Str(c.to_string())).collect();
            Some(Value::Array(chars))
        }

        // --- Mixed math & interpolation ---
        "multiplymultiply_intint" => {
            let base = a(args, 0).as_i32();
            let exp = a(args, 1).as_i32();
            let res = if exp < 0 { 0 } else { base.wrapping_pow(exp as u32) };
            Some(Value::Int(res))
        }
        "multiply_intfloat" => Some(Value::Float((a(args, 0).as_i32() as f32) * a(args, 1).as_f32())),
        "divide_intfloat" => {
            let d = a(args, 1).as_f32();
            Some(Value::Float(if d == 0.0 { 0.0 } else { (a(args, 0).as_i32() as f32) / d }))
        }
        "maprange" => {
            // UKismetMathLibrary::execMapRange @ 0x1429bd000 (UNCLAMPED linear remap)
            let (val, in_a, in_b, out_a, out_b) = (
                a(args, 0).as_f32(),
                a(args, 1).as_f32(),
                a(args, 2).as_f32(),
                a(args, 3).as_f32(),
                a(args, 4).as_f32(),
            );
            let out = if in_b == in_a {
                out_a
            } else {
                out_a + ((out_b - out_a) * (val - in_a)) / (in_b - in_a)
            };
            Some(Value::Float(out))
        }
        "fmod" => {
            // UKismetMathLibrary::FMod @ 0x1425ad130: FMod(Dividend, Divisor, Remainder out) -> int quotient
            let dividend = a(args, 0).as_f32();
            let divisor = a(args, 1).as_f32();
            let (q, rem) = if divisor == 0.0 {
                (0, 0.0)
            } else {
                let quot_f = dividend / divisor;
                let sign = if quot_f < 0.0 { -1 } else { 1 };
                let q = (quot_f.abs().floor() as i32) * sign;
                (q, dividend % divisor)
            };
            if args.len() > 2 {
                args[2] = Value::Float(rem);
            }
            Some(Value::Int(q))
        }
        "finterpto" | "finterp_to" => Some(Value::Float(finterp_to(
            a(args, 0).as_f32(),
            a(args, 1).as_f32(),
            a(args, 2).as_f32(),
            a(args, 3).as_f32(),
        ))),
        "finterpto_constant" => Some(Value::Float(finterp_constant(
            a(args, 0).as_f32(),
            a(args, 1).as_f32(),
            a(args, 2).as_f32(),
            a(args, 3).as_f32(),
        ))),
        "vinterpto" => {
            let (cur, tgt, dt, spd) = (a(args, 0).as_vector(), a(args, 1).as_vector(), a(args, 2).as_f32(), a(args, 3).as_f32());
            Some(Value::Vector(Vec3::new(
                finterp_to(cur.x, tgt.x, dt, spd),
                finterp_to(cur.y, tgt.y, dt, spd),
                finterp_to(cur.z, tgt.z, dt, spd),
            )))
        }
        "vinterpto_constant" => {
            let (cur, tgt, dt, spd) = (a(args, 0).as_vector(), a(args, 1).as_vector(), a(args, 2).as_f32(), a(args, 3).as_f32());
            let delta = Vec3::new(tgt.x - cur.x, tgt.y - cur.y, tgt.z - cur.z);
            let dist = delta.len();
            let step = spd * dt;
            if dist <= step || dist < 1e-6 {
                Some(Value::Vector(tgt))
            } else {
                let s = step / dist;
                Some(Value::Vector(Vec3::new(cur.x + delta.x * s, cur.y + delta.y * s, cur.z + delta.z * s)))
            }
        }
        "rinterpto" => {
            let (cur, tgt, dt, spd) = (a(args, 0).as_rotator(), a(args, 1).as_rotator(), a(args, 2).as_f32(), a(args, 3).as_f32());
            if spd <= 0.0 {
                Some(Value::Rotator(tgt))
            } else {
                let alpha = (dt * spd).clamp(0.0, 1.0);
                let dp = normalize_axis(tgt.pitch - cur.pitch);
                let dy = normalize_axis(tgt.yaw - cur.yaw);
                let dr = normalize_axis(tgt.roll - cur.roll);
                Some(Value::Rotator(Rotator::new(
                    normalize_axis(cur.pitch + dp * alpha),
                    normalize_axis(cur.yaw + dy * alpha),
                    normalize_axis(cur.roll + dr * alpha),
                )))
            }
        }
        "rinterpto_constant" => {
            let (cur, tgt, dt, spd) = (a(args, 0).as_rotator(), a(args, 1).as_rotator(), a(args, 2).as_f32(), a(args, 3).as_f32());
            let step = spd * dt;
            let dp = normalize_axis(tgt.pitch - cur.pitch).clamp(-step, step);
            let dy = normalize_axis(tgt.yaw - cur.yaw).clamp(-step, step);
            let dr = normalize_axis(tgt.roll - cur.roll).clamp(-step, step);
            Some(Value::Rotator(Rotator::new(
                normalize_axis(cur.pitch + dp),
                normalize_axis(cur.yaw + dy),
                normalize_axis(cur.roll + dr),
            )))
        }
        "cinterpto" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            let (dt, spd) = (a(args, 2).as_f32(), a(args, 3).as_f32());
            Some(make_linear_color(
                finterp_to(r0, r1, dt, spd),
                finterp_to(g0, g1, dt, spd),
                finterp_to(b0, b1, dt, spd),
                finterp_to(a0, a1, dt, spd),
            ))
        }
        "ease" => {
            let (x, y, alpha) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32().clamp(0.0, 1.0));
            Some(Value::Float(x + (y - x) * alpha))
        }
        "fwrap" => {
            let (val, lo, hi) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32());
            let span = hi - lo;
            if span <= 0.0 {
                Some(Value::Float(lo))
            } else {
                let mut r = (val - lo) % span;
                if r < 0.0 {
                    r += span;
                }
                Some(Value::Float(lo + r))
            }
        }
        "gridsnap_float" | "grid_snap" => {
            let (val, grid) = (a(args, 0).as_f32(), a(args, 1).as_f32());
            Some(Value::Float(if grid == 0.0 { val } else { (val / grid).round() * grid }))
        }
        "nearlyequal_vectorvector" => {
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Bool(
                (u.x - v.x).abs() <= tol && (u.y - v.y).abs() <= tol && (u.z - v.z).abs() <= tol,
            ))
        }
        "inrange_intint" => {
            let (val, lo, hi) = (a(args, 0).as_i32(), a(args, 1).as_i32(), a(args, 2).as_i32());
            let inc_lo = args.get(3).is_none_or(Value::as_bool);
            let inc_hi = args.get(4).is_none_or(Value::as_bool);
            Some(Value::Bool((if inc_lo { val >= lo } else { val > lo }) && (if inc_hi { val <= hi } else { val < hi })))
        }

        // --- Vector2D ---
        "makevector2d" => Some(make_vector2d(a(args, 0).as_f32(), a(args, 1).as_f32())),
        "breakvector2d" => {
            let (x, y) = as_vector2d(&a(args, 0));
            if args.len() > 1 {
                args[1] = Value::Float(x);
            }
            if args.len() > 2 {
                args[2] = Value::Float(y);
            }
            None
        }
        "conv_vectortovector2d" => {
            let v = a(args, 0).as_vector();
            Some(make_vector2d(v.x, v.y))
        }
        "conv_vector2dtovector" => {
            let (x, y) = as_vector2d(&a(args, 0));
            let z = args.get(1).map_or(0.0, Value::as_f32);
            Some(Value::Vector(Vec3::new(x, y, z)))
        }
        "vsize2d" => {
            let (x, y) = as_vector2d(&a(args, 0));
            Some(Value::Float((x * x + y * y).sqrt()))
        }
        "vsize2dsquared" => {
            let (x, y) = as_vector2d(&a(args, 0));
            Some(Value::Float(x * x + y * y))
        }
        "add_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            Some(make_vector2d(x0 + x1, y0 + y1))
        }
        "subtract_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            Some(make_vector2d(x0 - x1, y0 - y1))
        }
        "multiply_vector2dfloat" => {
            let (x, y) = as_vector2d(&a(args, 0));
            let s = a(args, 1).as_f32();
            Some(make_vector2d(x * s, y * s))
        }
        "multiply_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            Some(make_vector2d(x0 * x1, y0 * y1))
        }
        "divide_vector2dfloat" => {
            let (x, y) = as_vector2d(&a(args, 0));
            let s = a(args, 1).as_f32();
            Some(if s == 0.0 { make_vector2d(0.0, 0.0) } else { make_vector2d(x / s, y / s) })
        }
        "normal2d" => {
            let (x, y) = as_vector2d(&a(args, 0));
            let len = (x * x + y * y).sqrt();
            Some(if len > 1e-8 { make_vector2d(x / len, y / len) } else { make_vector2d(0.0, 0.0) })
        }
        "dot_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            Some(Value::Float(x0 * x1 + y0 * y1))
        }
        "equalequal_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            Some(Value::Bool((x0 - x1).abs() <= tol && (y0 - y1).abs() <= tol))
        }
        "notequal_vector2dvector2d" => {
            let ((x0, y0), (x1, y1)) = (as_vector2d(&a(args, 0)), as_vector2d(&a(args, 1)));
            let tol = if args.len() >= 3 { a(args, 2).as_f32() } else { 1e-4 };
            Some(Value::Bool((x0 - x1).abs() > tol || (y0 - y1).abs() > tol))
        }

        // --- Vector / Rotator / Transform extensions ---
        "getforwardvector" => Some(Value::Vector(rotator_axes(a(args, 0).as_rotator()).0)),
        "getrightvector" => Some(Value::Vector(rotator_axes(a(args, 0).as_rotator()).1)),
        "getupvector" => Some(Value::Vector(rotator_axes(a(args, 0).as_rotator()).2)),
        "getaxes" => {
            let (x, y, z) = rotator_axes(a(args, 0).as_rotator());
            if args.len() > 1 {
                args[1] = Value::Vector(x);
            }
            if args.len() > 2 {
                args[2] = Value::Vector(y);
            }
            if args.len() > 3 {
                args[3] = Value::Vector(z);
            }
            None
        }
        "findlookatrotation" => {
            let start = a(args, 0).as_vector();
            let tgt = a(args, 1).as_vector();
            let dir = Vec3::new(tgt.x - start.x, tgt.y - start.y, tgt.z - start.z);
            Some(Value::Rotator(vec_to_rotator(dir)))
        }
        "makerotfromx" => Some(Value::Rotator(vec_to_rotator(a(args, 0).as_vector()))),
        "makerotfromy" => {
            let y = a(args, 0).as_vector();
            let x = Vec3::new(y.y, -y.x, 0.0);
            Some(Value::Rotator(vec_to_rotator(x)))
        }
        "makerotfromz" => {
            let z = a(args, 0).as_vector().normalized(1e-6);
            let fallback = if z.z.abs() < 0.99 { Vec3::new(0.0, 0.0, 1.0) } else { Vec3::new(1.0, 0.0, 0.0) };
            let x = fallback.cross(z).normalized(1e-6);
            Some(Value::Rotator(vec_to_rotator(x)))
        }
        "makerotfromxy" | "makerotfromxz" => Some(Value::Rotator(vec_to_rotator(a(args, 0).as_vector()))),
        "makerotfromyx" | "makerotfromzx" => Some(Value::Rotator(vec_to_rotator(a(args, 1).as_vector()))),
        "makerotfromyz" => {
            let x = a(args, 0).as_vector().cross(a(args, 1).as_vector());
            Some(Value::Rotator(vec_to_rotator(x)))
        }
        "makerotfromzy" => {
            let x = a(args, 1).as_vector().cross(a(args, 0).as_vector());
            Some(Value::Rotator(vec_to_rotator(x)))
        }
        "composerotators" => {
            let qa = rotator_to_quat(a(args, 0).as_rotator());
            let qb = rotator_to_quat(a(args, 1).as_rotator());
            Some(Value::Rotator(quat_to_rotator(quat_mul(qb, qa))))
        }
        "negaterotator" => {
            let r = a(args, 0).as_rotator();
            Some(Value::Rotator(Rotator::new(-r.pitch, -r.yaw, -r.roll)))
        }
        "normalizeddeltarotator" => {
            let ra = a(args, 0).as_rotator();
            let rb = a(args, 1).as_rotator();
            Some(Value::Rotator(Rotator::new(
                normalize_axis(ra.pitch - rb.pitch),
                normalize_axis(ra.yaw - rb.yaw),
                normalize_axis(ra.roll - rb.roll),
            )))
        }
        "rlerp" => {
            let ra = a(args, 0).as_rotator();
            let rb = a(args, 1).as_rotator();
            let alpha = a(args, 2).as_f32();
            let shortest = args.get(3).is_none_or(Value::as_bool);
            let (dp, dy, dr) = if shortest {
                (
                    normalize_axis(rb.pitch - ra.pitch),
                    normalize_axis(rb.yaw - ra.yaw),
                    normalize_axis(rb.roll - ra.roll),
                )
            } else {
                (rb.pitch - ra.pitch, rb.yaw - ra.yaw, rb.roll - ra.roll)
            };
            Some(Value::Rotator(Rotator::new(
                ra.pitch + dp * alpha,
                ra.yaw + dy * alpha,
                ra.roll + dr * alpha,
            )))
        }
        "rotateangleaxis" => {
            // RotateAngleAxis(InVect, AngleDeg, Axis) -> Vector (Rodrigues' formula)
            let v = a(args, 0).as_vector();
            let (s, c) = a(args, 1).as_f32().to_radians().sin_cos();
            let k = a(args, 2).as_vector().normalized(1e-6);
            let kv = k.cross(v);
            let kdotv = k.dot(v);
            Some(Value::Vector(Vec3::new(
                v.x * c + kv.x * s + k.x * kdotv * (1.0 - c),
                v.y * c + kv.y * s + k.y * kdotv * (1.0 - c),
                v.z * c + kv.z * s + k.z * kdotv * (1.0 - c),
            )))
        }
        "greatergreater_vectorrotator" => {
            Some(Value::Vector(rotate_vector_by_rotator(a(args, 0).as_vector(), a(args, 1).as_rotator())))
        }
        "lessless_vectorrotator" => {
            Some(Value::Vector(unrotate_vector_by_rotator(a(args, 0).as_vector(), a(args, 1).as_rotator())))
        }
        "projectvectorontoplane" => {
            let v = a(args, 0).as_vector();
            let n = a(args, 1).as_vector().normalized(1e-6);
            let d = v.dot(n);
            Some(Value::Vector(Vec3::new(v.x - n.x * d, v.y - n.y * d, v.z - n.z * d)))
        }
        "projectvectorontovector" => {
            let v = a(args, 0).as_vector();
            let t = a(args, 1).as_vector();
            let t2 = t.len_sq();
            if t2 <= 1e-8 {
                Some(Value::Vector(Vec3::ZERO))
            } else {
                let s = v.dot(t) / t2;
                Some(Value::Vector(Vec3::new(t.x * s, t.y * s, t.z * s)))
            }
        }
        "mirrorvectorbynormal" | "getreflectionvector" => {
            let v = a(args, 0).as_vector();
            let n = a(args, 1).as_vector().normalized(1e-6);
            let d2 = 2.0 * v.dot(n);
            Some(Value::Vector(Vec3::new(v.x - n.x * d2, v.y - n.y * d2, v.z - n.z * d2)))
        }
        "conv_floattovector" | "conv_inttovector" => {
            let s = a(args, 0).as_f32();
            Some(Value::Vector(Vec3::new(s, s, s)))
        }
        "vector_distance" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Float(Vec3::new(u.x - v.x, u.y - v.y, u.z - v.z).len()))
        }
        "vector_distancesquared" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Float(Vec3::new(u.x - v.x, u.y - v.y, u.z - v.z).len_sq()))
        }
        "vector_distance2d" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            let (dx, dy) = (u.x - v.x, u.y - v.y);
            Some(Value::Float((dx * dx + dy * dy).sqrt()))
        }
        "vector_distance2dsquared" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            let (dx, dy) = (u.x - v.x, u.y - v.y);
            Some(Value::Float(dx * dx + dy * dy))
        }
        "vector_normalizesafe" => {
            let v = a(args, 0).as_vector();
            let tol = if args.len() >= 2 { a(args, 1).as_f32() } else { 1e-8 };
            Some(Value::Vector(v.normalized(tol)))
        }
        "vector_clampsize" => {
            let v = a(args, 0).as_vector();
            let (lo, hi) = (a(args, 1).as_f32(), a(args, 2).as_f32());
            let len = v.len();
            if len <= 1e-8 {
                Some(Value::Vector(Vec3::ZERO))
            } else {
                let target_len = len.clamp(lo, hi);
                let s = target_len / len;
                Some(Value::Vector(Vec3::new(v.x * s, v.y * s, v.z * s)))
            }
        }
        "vector_clampsizemax" => {
            let v = a(args, 0).as_vector();
            let hi = a(args, 1).as_f32().max(0.0);
            let len = v.len();
            if len > hi && len > 1e-8 {
                let s = hi / len;
                Some(Value::Vector(Vec3::new(v.x * s, v.y * s, v.z * s)))
            } else {
                Some(Value::Vector(v))
            }
        }
        "vector_isnearlyzero" => {
            let v = a(args, 0).as_vector();
            let tol = if args.len() >= 2 { a(args, 1).as_f32() } else { 1e-4 };
            Some(Value::Bool(v.x.abs() <= tol && v.y.abs() <= tol && v.z.abs() <= tol))
        }
        "getdirectionunitvector" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Vector(Vec3::new(v.x - u.x, v.y - u.y, v.z - u.z).normalized(1e-8)))
        }
        "inversetransformlocation" => {
            let t = a(args, 0).as_transform();
            let p = a(args, 1).as_vector();
            let rel = Vec3::new(p.x - t.translation.x, p.y - t.translation.y, p.z - t.translation.z);
            let unrot = quat_inverse(t.rotation).rotate_vector(rel);
            let inv_s = |val: f32, s: f32| if s.abs() < 1e-8 { 0.0 } else { val / s };
            Some(Value::Vector(Vec3::new(
                inv_s(unrot.x, t.scale3d.x),
                inv_s(unrot.y, t.scale3d.y),
                inv_s(unrot.z, t.scale3d.z),
            )))
        }
        "transformdirection" => {
            let t = a(args, 0).as_transform();
            Some(Value::Vector(t.rotation.rotate_vector(a(args, 1).as_vector())))
        }
        "inversetransformdirection" => {
            let t = a(args, 0).as_transform();
            Some(Value::Vector(quat_inverse(t.rotation).rotate_vector(a(args, 1).as_vector())))
        }
        "composetransforms" => {
            let ta = a(args, 0).as_transform();
            let tb = a(args, 1).as_transform();
            Some(Value::Transform(Transform {
                rotation: quat_mul(tb.rotation, ta.rotation),
                translation: tb.transform_position(ta.translation),
                scale3d: Vec3::new(ta.scale3d.x * tb.scale3d.x, ta.scale3d.y * tb.scale3d.y, ta.scale3d.z * tb.scale3d.z),
            }))
        }
        "inverttransform" => {
            let t = a(args, 0).as_transform();
            let inv_r = quat_inverse(t.rotation);
            let inv_s = Vec3::new(
                if t.scale3d.x.abs() < 1e-8 { 0.0 } else { 1.0 / t.scale3d.x },
                if t.scale3d.y.abs() < 1e-8 { 0.0 } else { 1.0 / t.scale3d.y },
                if t.scale3d.z.abs() < 1e-8 { 0.0 } else { 1.0 / t.scale3d.z },
            );
            let scaled = Vec3::new(
                -t.translation.x * inv_s.x,
                -t.translation.y * inv_s.y,
                -t.translation.z * inv_s.z,
            );
            Some(Value::Transform(Transform {
                rotation: inv_r,
                translation: inv_r.rotate_vector(scaled),
                scale3d: inv_s,
            }))
        }
        "tlerp" => {
            let ta = a(args, 0).as_transform();
            let tb = a(args, 1).as_transform();
            let alpha = a(args, 2).as_f32();
            Some(Value::Transform(Transform {
                rotation: ta.rotation,
                translation: Vec3::new(
                    ta.translation.x + (tb.translation.x - ta.translation.x) * alpha,
                    ta.translation.y + (tb.translation.y - ta.translation.y) * alpha,
                    ta.translation.z + (tb.translation.z - ta.translation.z) * alpha,
                ),
                scale3d: Vec3::new(
                    ta.scale3d.x + (tb.scale3d.x - ta.scale3d.x) * alpha,
                    ta.scale3d.y + (tb.scale3d.y - ta.scale3d.y) * alpha,
                    ta.scale3d.z + (tb.scale3d.z - ta.scale3d.z) * alpha,
                ),
            }))
        }

        // --- Color / LinearColor ---
        "makecolor" => Some(make_linear_color(
            a(args, 0).as_f32(),
            a(args, 1).as_f32(),
            a(args, 2).as_f32(),
            if args.len() >= 4 { a(args, 3).as_f32() } else { 1.0 },
        )),
        "breakcolor" => {
            let (r, g, b, al) = as_linear_color(&a(args, 0));
            if args.len() > 1 {
                args[1] = Value::Float(r);
            }
            if args.len() > 2 {
                args[2] = Value::Float(g);
            }
            if args.len() > 3 {
                args[3] = Value::Float(b);
            }
            if args.len() > 4 {
                args[4] = Value::Float(al);
            }
            None
        }
        "selectcolor" | "selectcolor_internal" | "selectname" => {
            Some(if a(args, 2).as_bool() { a(args, 0) } else { a(args, 1) })
        }
        "linearcolorlerp" | "linearcolorlerpusinghsv" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            let t = a(args, 2).as_f32();
            Some(make_linear_color(
                r0 + (r1 - r0) * t,
                g0 + (g1 - g0) * t,
                b0 + (b1 - b0) * t,
                a0 + (a1 - a0) * t,
            ))
        }
        "conv_linearcolortocolor" => {
            let (r, g, b, al) = as_linear_color(&a(args, 0));
            let to_u8 = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            Some(make_color_u8(to_u8(r), to_u8(g), to_u8(b), to_u8(al)))
        }
        "conv_colortolinearcolor" => {
            let c = a(args, 0);
            let to_f = |field: &str| f32::from(c.get_struct_field(field).as_u8()) / 255.0;
            Some(make_linear_color(to_f("R"), to_f("G"), to_f("B"), to_f("A")))
        }
        "conv_vectortolinearcolor" => {
            let v = a(args, 0).as_vector();
            Some(make_linear_color(v.x, v.y, v.z, 1.0))
        }
        "conv_linearcolortovector" => {
            let (r, g, b, _) = as_linear_color(&a(args, 0));
            Some(Value::Vector(Vec3::new(r, g, b)))
        }
        "hsvtorgb" => {
            let (h, s, val, al) = (a(args, 0).as_f32(), a(args, 1).as_f32(), a(args, 2).as_f32(), args.get(3).map_or(1.0, Value::as_f32));
            let c = val * s;
            let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
            let m = val - c;
            let (rp, gp, bp) = match ((h % 360.0 + 360.0) % 360.0) as i32 {
                0..=59 => (c, x, 0.0),
                60..=119 => (x, c, 0.0),
                120..=179 => (0.0, c, x),
                180..=239 => (0.0, x, c),
                240..=299 => (x, 0.0, c),
                _ => (c, 0.0, x),
            };
            Some(make_linear_color(rp + m, gp + m, bp + m, al))
        }
        "rgbtohsv" => {
            let (r, g, b, al) = as_linear_color(&a(args, 0));
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let d = max - min;
            let h = if d <= 1e-6 {
                0.0
            } else if (max - r).abs() <= 1e-6 {
                60.0 * (((g - b) / d) % 6.0)
            } else if (max - g).abs() <= 1e-6 {
                60.0 * ((b - r) / d + 2.0)
            } else {
                60.0 * ((r - g) / d + 4.0)
            };
            let s = if max <= 1e-6 { 0.0 } else { d / max };
            if args.len() > 1 {
                args[1] = Value::Float(if h < 0.0 { h + 360.0 } else { h });
            }
            if args.len() > 2 {
                args[2] = Value::Float(s);
            }
            if args.len() > 3 {
                args[3] = Value::Float(max);
            }
            if args.len() > 4 {
                args[4] = Value::Float(al);
            }
            None
        }
        "multiply_linearcolorfloat" => {
            let (r, g, b, al) = as_linear_color(&a(args, 0));
            let s = a(args, 1).as_f32();
            Some(make_linear_color(r * s, g * s, b * s, al * s))
        }
        "multiply_linearcolorlinearcolor" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            Some(make_linear_color(r0 * r1, g0 * g1, b0 * b1, a0 * a1))
        }
        "add_linearcolorlinearcolor" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            Some(make_linear_color(r0 + r1, g0 + g1, b0 + b1, a0 + a1))
        }
        "subtract_linearcolorlinearcolor" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            Some(make_linear_color(r0 - r1, g0 - g1, b0 - b1, a0 - a1))
        }
        "equalequal_linearcolorlinearcolor" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            Some(Value::Bool(
                (r0 - r1).abs() <= 1e-4 && (g0 - g1).abs() <= 1e-4 && (b0 - b1).abs() <= 1e-4 && (a0 - a1).abs() <= 1e-4,
            ))
        }
        "notequal_linearcolorlinearcolor" => {
            let (r0, g0, b0, a0) = as_linear_color(&a(args, 0));
            let (r1, g1, b1, a1) = as_linear_color(&a(args, 1));
            Some(Value::Bool(
                (r0 - r1).abs() > 1e-4 || (g0 - g1).abs() > 1e-4 || (b0 - b1).abs() > 1e-4 || (a0 - a1).abs() > 1e-4,
            ))
        }

        // --- Curve evaluation ---
        "getfloatvalue" => {
            let time = a(args, 0).as_f32();
            let val = target
                .and_then(|id| host.eval_float_curve(id, time))
                .unwrap_or(0.0);
            Some(Value::Float(val))
        }
        "getvectorvalue" => {
            let time = a(args, 0).as_f32();
            let val = target
                .and_then(|id| host.eval_float_curve(id, time))
                .map_or(Vec3::ZERO, |f| Vec3::new(f, f, f));
            Some(Value::Vector(val))
        }

        // --- KismetTextLibrary extensions ---
        "format" => {
            let fmt = a(args, 0).as_str_value();
            let rendered = format_text_template(&fmt, &a(args, 1));
            Some(Value::Text(FText::from_string(rendered)))
        }
        "conv_bytetotext" => Some(Value::Text(FText::from_string(a(args, 0).as_u8().to_string()))),
        "conv_booltotext" => Some(Value::Text(FText::from_string(if a(args, 0).as_bool() { "true" } else { "false" }))),
        "conv_vectortotext" | "conv_rotatortotext" | "conv_objecttotext" => {
            Some(Value::Text(FText::from_string(a(args, 0).as_str_value())))
        }
        "texttoupper" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value().to_uppercase()))),
        "texttolower" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value().to_lowercase()))),
        "texttrimpreceding" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value().trim_start()))),
        "texttrimtrailing" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value().trim_end()))),
        "texttrimprecedingandtrailing" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value().trim()))),
        "findtextinlocalizationtable" => {
            let ns = a(args, 0).as_str_value();
            let key = a(args, 1).as_str_value();
            if let Some(found) = host.memory.localized_strings.get(&(ns, key)).cloned() {
                if args.len() > 2 {
                    args[2] = Value::Text(FText::from_string(found));
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }

        // --- KismetInputLibrary & KismetNodeHelperLibrary ---
        "equalequal_keykey" => {
            let k0 = key_name(&a(args, 0));
            let k1 = key_name(&a(args, 1));
            Some(Value::Bool(k0.eq_ignore_ascii_case(&k1)))
        }
        "notequal_keykey" => {
            let k0 = key_name(&a(args, 0));
            let k1 = key_name(&a(args, 1));
            Some(Value::Bool(!k0.eq_ignore_ascii_case(&k1)))
        }
        "getkey" => {
            let k = a(args, 0).get_struct_field("Key");
            if matches!(k, Value::None) {
                let mut fields = BTreeMap::new();
                fields.insert("KeyName".into(), Value::Name("None".into()));
                Some(Value::Struct { type_name: "Key".into(), fields })
            } else {
                Some(k)
            }
        }
        "key_isvalid" => {
            let k = key_name(&a(args, 0));
            Some(Value::Bool(!k.is_empty() && !k.eq_ignore_ascii_case("None")))
        }
        "getvalidindex" => Some(Value::Byte(a(args, 1).as_u8())),
        "getenumeratorvaluefromindex" => Some(Value::Byte(a(args, 1).as_u8())),
        "getenumeratorname" => Some(Value::Name(format!("Enum_{}", a(args, 1).as_u8()))),
        "getenumeratoruserfriendlyname" => Some(Value::Str(format!("Enum_{}", a(args, 1).as_u8()))),

        // --- Additional trig / misc ---
        "not_preint" => Some(Value::Int(!a(args, 0).as_i32())),
        "degasin" => Some(Value::Float(a(args, 0).as_f32().clamp(-1.0, 1.0).asin().to_degrees())),
        "degacos" => Some(Value::Float(a(args, 0).as_f32().clamp(-1.0, 1.0).acos().to_degrees())),
        "degatan" => Some(Value::Float(a(args, 0).as_f32().atan().to_degrees())),
        "degatan2" => Some(Value::Float(a(args, 0).as_f32().atan2(a(args, 1).as_f32()).to_degrees())),
        "hypot" => Some(Value::Float(a(args, 0).as_f32().hypot(a(args, 1).as_f32()))),
        "utcnow" | "now" => {
            let mut fields = BTreeMap::new();
            fields.insert("Ticks".into(), Value::Int64((host.world_time_seconds() * 10_000_000.0) as i64));
            Some(Value::Struct { type_name: "DateTime".into(), fields })
        }
        "timespanfromseconds" | "fromseconds" => {
            // UKismetMathLibrary::execFromSeconds @ 0x1429c3db0
            let mut fields = BTreeMap::new();
            fields.insert("Ticks".into(), Value::Int64((a(args, 0).as_f32() as f64 * 10_000_000.0) as i64));
            Some(Value::Struct { type_name: "Timespan".into(), fields })
        }
        "astimespan_timespan" => {
            // UKismetTextLibrary::AsTimespan_Timespan @ 0x1425c1ed0
            let ticks = a(args, 0).get_struct_field("Ticks").as_i64();
            let neg = ticks < 0;
            let total_secs = ticks.unsigned_abs() / 10_000_000;
            let h = total_secs / 3600;
            let m = (total_secs % 3600) / 60;
            let s = total_secs % 60;
            let prefix = if neg { "-" } else { "" };
            let txt = if h > 0 {
                format!("{prefix}{h:02}:{m:02}:{s:02}")
            } else {
                format!("{prefix}{m:02}:{s:02}")
            };
            Some(Value::Text(FText::from_string(txt)))
        }
        "gettotalseconds" => {
            let ticks = a(args, 0).get_struct_field("Ticks").as_i64();
            Some(Value::Float((ticks as f64 / 10_000_000.0) as f32))
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

fn key_name(v: &Value) -> String {
    match v {
        Value::Struct { .. } => {
            let kn = v.get_struct_field("KeyName");
            if matches!(kn, Value::None) {
                v.as_str_value()
            } else {
                kn.as_str_value()
            }
        }
        _ => v.as_str_value(),
    }
}
