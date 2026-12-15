//! UE 4.5 `UKismetArrayLibrary` native thunks (`Array_Add`, `Array_Length`, `Array_Get`, `Array_Set`, etc.).

use crate::host::VmError;
use crate::value::Value;

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "array_add"
            | "array_addunique"
            | "array_length"
            | "array_lastindex"
            | "array_get"
            | "array_set"
            | "array_remove"
            | "array_removeitem"
            | "array_clear"
            | "array_insert"
            | "array_resize"
            | "array_find"
            | "array_contains"
            | "array_append"
            | "array_isvalidindex"
            | "array_swap"
            | "array_reverse"
            | "array_identical"
    )
}

fn ensure_array(args: &mut [Value], idx: usize) -> Option<&mut Vec<Value>> {
    let slot = args.get_mut(idx)?;
    if !matches!(slot, Value::Array(_)) {
        *slot = Value::Array(Vec::new());
    }
    match slot {
        Value::Array(v) => Some(v),
        _ => unreachable!(),
    }
}

pub fn call(lower_name: &str, args: &mut [Value]) -> Result<Option<Option<Value>>, VmError> {
    let res: Option<Value> = match lower_name {
        "array_add" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let idx = if let Some(arr) = ensure_array(args, 0) {
                arr.push(item);
                (arr.len() - 1) as i32
            } else {
                -1
            };
            Some(Value::Int(idx))
        }
        "array_addunique" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let idx = if let Some(arr) = ensure_array(args, 0) {
                if arr.iter().any(|x| x.ue_eq(&item)) {
                    -1
                } else {
                    arr.push(item);
                    (arr.len() - 1) as i32
                }
            } else {
                -1
            };
            Some(Value::Int(idx))
        }
        "array_length" => {
            let len = match args.first() {
                Some(Value::Array(v)) => v.len() as i32,
                _ => 0,
            };
            Some(Value::Int(len))
        }
        "array_lastindex" => {
            let last = match args.first() {
                Some(Value::Array(v)) => (v.len() as i32) - 1,
                _ => -1,
            };
            Some(Value::Int(last))
        }
        "array_get" => {
            // Array_Get(TargetArray, Index, Item out)
            let idx = args.get(1).map_or(-1, Value::as_i32);
            let val = match args.first() {
                Some(Value::Array(v)) if idx >= 0 && (idx as usize) < v.len() => v[idx as usize].clone(),
                _ => Value::None,
            };
            if let Some(out) = args.get_mut(2) {
                *out = val.clone();
            }
            Some(val)
        }
        "array_set" => {
            // Array_Set(TargetArray, Index, Item, bSizeToFit)
            let idx = args.get(1).map_or(-1, Value::as_i32);
            let item = args.get(2).cloned().unwrap_or(Value::None);
            let size_to_fit = args.get(3).is_some_and(Value::as_bool);
            if idx >= 0
                && let Some(arr) = ensure_array(args, 0)
            {
                let i = idx as usize;
                if i >= arr.len() && size_to_fit {
                    arr.resize(i + 1, Value::None);
                }
                if i < arr.len() {
                    arr[i] = item;
                }
            }
            None
        }
        "array_remove" => {
            let idx = args.get(1).map_or(-1, Value::as_i32);
            if idx >= 0
                && let Some(arr) = ensure_array(args, 0)
                && (idx as usize) < arr.len()
            {
                arr.remove(idx as usize);
            }
            None
        }
        "array_removeitem" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let removed = if let Some(arr) = ensure_array(args, 0) {
                let before = arr.len();
                arr.retain(|x| !x.ue_eq(&item));
                arr.len() != before
            } else {
                false
            };
            Some(Value::Bool(removed))
        }
        "array_clear" => {
            if let Some(arr) = ensure_array(args, 0) {
                arr.clear();
            }
            None
        }
        "array_insert" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let idx = args.get(2).map_or(0, Value::as_i32).max(0) as usize;
            if let Some(arr) = ensure_array(args, 0) {
                let pos = idx.min(arr.len());
                arr.insert(pos, item);
            }
            None
        }
        "array_resize" => {
            let size = args.get(1).map_or(0, Value::as_i32).max(0) as usize;
            if let Some(arr) = ensure_array(args, 0) {
                arr.resize(size, Value::None);
            }
            None
        }
        "array_find" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let pos = match args.first() {
                Some(Value::Array(v)) => v.iter().position(|x| x.ue_eq(&item)).map_or(-1, |i| i as i32),
                _ => -1,
            };
            Some(Value::Int(pos))
        }
        "array_contains" => {
            let item = args.get(1).cloned().unwrap_or(Value::None);
            let has = match args.first() {
                Some(Value::Array(v)) => v.iter().any(|x| x.ue_eq(&item)),
                _ => false,
            };
            Some(Value::Bool(has))
        }
        "array_append" => {
            let extra = match args.get(1) {
                Some(Value::Array(v)) => v.clone(),
                _ => Vec::new(),
            };
            if let Some(arr) = ensure_array(args, 0) {
                arr.extend(extra);
            }
            None
        }
        "array_isvalidindex" => {
            let idx = args.get(1).map_or(-1, Value::as_i32);
            let ok = match args.first() {
                Some(Value::Array(v)) => idx >= 0 && (idx as usize) < v.len(),
                _ => false,
            };
            Some(Value::Bool(ok))
        }
        "array_swap" => {
            let i = args.get(1).map_or(-1, Value::as_i32);
            let j = args.get(2).map_or(-1, Value::as_i32);
            if i >= 0
                && j >= 0
                && let Some(arr) = ensure_array(args, 0)
                && (i as usize) < arr.len()
                && (j as usize) < arr.len()
            {
                arr.swap(i as usize, j as usize);
            }
            None
        }
        "array_reverse" => {
            if let Some(arr) = ensure_array(args, 0) {
                arr.reverse();
            }
            None
        }
        "array_identical" => {
            let eq = match (args.first(), args.get(1)) {
                (Some(Value::Array(a)), Some(Value::Array(b))) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.ue_eq(y)),
                _ => false,
            };
            Some(Value::Bool(eq))
        }
        _ => return Ok(None),
    };
    Ok(Some(res))
}
