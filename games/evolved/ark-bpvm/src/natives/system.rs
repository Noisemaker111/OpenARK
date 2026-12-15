//! UE 4.5 `UKismetSystemLibrary` and `UKismetTextLibrary` native thunks.

use crate::host::{MemoryHost, VmError, VmHost};
use crate::value::{FText, ObjectId, Value};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "isvalid"
            | "isvalidclass"
            | "getobjectname"
            | "getdisplayname"
            | "getclassdisplayname"
            | "getobjectclass"
            | "classischildof"
            | "printstring"
            | "printtext"
            | "conv_stringtotext"
            | "conv_texttostring"
            | "conv_inttotext"
            | "conv_floattotext"
            | "conv_nametotext"
            | "equalequal_texttext"
            | "equalequal_ignorecase_texttext"
            | "notequal_texttext"
            | "textisempty"
    )
}

pub fn call(
    host: &mut MemoryHost,
    _target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let res: Option<Value> = match lower_name {
        "isvalid" => {
            let ok = args.first().and_then(Value::as_object).is_some_and(|id| host.objects.contains_key(&id));
            Some(Value::Bool(ok))
        }
        "isvalidclass" => {
            let ok = matches!(args.first(), Some(Value::Class(Some(c))) if !c.is_empty());
            Some(Value::Bool(ok))
        }
        "getobjectname" | "getdisplayname" => {
            let name = args
                .first()
                .and_then(Value::as_object)
                .and_then(|id| host.objects.get(&id))
                .map(|o| o.name.clone())
                .unwrap_or_default();
            Some(Value::Str(name))
        }
        "getclassdisplayname" => {
            let name = match args.first() {
                Some(Value::Class(Some(c))) => c.clone(),
                Some(v) => v.as_object().and_then(|id| host.get_class_name(id)).unwrap_or_default(),
                None => String::new(),
            };
            Some(Value::Str(name))
        }
        "getobjectclass" => {
            let cls = args.first().and_then(Value::as_object).and_then(|id| host.get_class_name(id));
            Some(Value::Class(cls))
        }
        "classischildof" => {
            let ok = match (args.first(), args.get(1)) {
                (Some(Value::Class(Some(child))), Some(Value::Class(Some(parent)))) => host.class_is_child_of(child, parent),
                _ => false,
            };
            Some(Value::Bool(ok))
        }
        "printstring" | "printtext" => {
            // PrintString(WorldContextObject, InString, bPrintToScreen, bPrintToLog, TextColor, Duration)
            let msg = if args.len() >= 2 { args[1].as_str_value() } else { args.first().map_or_else(String::new, Value::as_str_value) };
            host.print_log.push(msg);
            None
        }
        "conv_stringtotext" => Some(Value::Text(FText::from_string(args.first().map_or_else(String::new, Value::as_str_value)))),
        "conv_texttostring" => Some(Value::Str(args.first().map_or_else(String::new, Value::as_str_value))),
        "conv_inttotext" => Some(Value::Text(FText::from_string(args.first().map_or(0, Value::as_i32).to_string()))),
        "conv_floattotext" => Some(Value::Text(FText::from_string(format!("{}", args.first().map_or(0.0, Value::as_f32))))),
        "conv_nametotext" => Some(Value::Text(FText::from_string(args.first().map_or_else(String::new, Value::as_str_value)))),
        "equalequal_texttext" => {
            let a = args.first().map_or_else(String::new, Value::as_str_value);
            let b = args.get(1).map_or_else(String::new, Value::as_str_value);
            Some(Value::Bool(a == b))
        }
        "equalequal_ignorecase_texttext" => {
            let a = args.first().map_or_else(String::new, Value::as_str_value);
            let b = args.get(1).map_or_else(String::new, Value::as_str_value);
            Some(Value::Bool(a.eq_ignore_ascii_case(&b)))
        }
        "notequal_texttext" => {
            let a = args.first().map_or_else(String::new, Value::as_str_value);
            let b = args.get(1).map_or_else(String::new, Value::as_str_value);
            Some(Value::Bool(a != b))
        }
        "textisempty" => Some(Value::Bool(args.first().map_or(true, |v| v.as_str_value().is_empty()))),
        _ => return Ok(None),
    };
    Ok(Some(res))
}
