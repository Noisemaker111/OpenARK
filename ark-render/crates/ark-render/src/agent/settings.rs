//! `SettingsGet` / `SettingsSet` for the agent channel: `UShooterGameUserSettings` fields
//! read and written on the game thread, then `ApplySettings(true)` + `SaveSettings`.
//!
//! Field offsets and the three function RVAs are from `ShooterGame.pdb` (pdbscan
//! `class UShooterGameUserSettings` / `class UGameUserSettings`, 2026-12-12, same game build
//! as the canvas in `target/release-bundle-v1009/ark_symbols.bin`): `GetUserSettings`
//! RVA 0x106c900, `ApplySettings` RVA 0x106ab10, `SaveSettings` (Shooter override)
//! RVA 0x106c8e0. Functions are resolved by mangled name at runtime, never by raw RVA.

use ark_contracts::agent::AgentResponse;
use core::ffi::c_void;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    U32,
    I32,
    F32,
    Bool,
}

/// One settings key as exposed to the client (the UE field name) and how to read/write it.
pub struct Field {
    pub key: &'static str,
    pub off: usize,
    pub kind: Kind,
}

/// `UGameUserSettings` (base, offsets < 0x128) and `UShooterGameUserSettings` fields that
/// are safe scalar settings. Arrays/strings are deliberately not exposed.
pub const FIELDS: &[Field] = &[
    Field { key: "bUseVSync", off: 0x028, kind: Kind::Bool },
    Field { key: "ResolutionSizeX", off: 0x100, kind: Kind::U32 },
    Field { key: "ResolutionSizeY", off: 0x104, kind: Kind::U32 },
    Field { key: "WindowPosX", off: 0x110, kind: Kind::I32 },
    Field { key: "WindowPosY", off: 0x114, kind: Kind::I32 },
    Field { key: "FullscreenMode", off: 0x11c, kind: Kind::I32 },
    Field { key: "MasterAudioVolume", off: 0x128, kind: Kind::F32 },
    Field { key: "MusicAudioVolume", off: 0x12c, kind: Kind::F32 },
    Field { key: "SFXAudioVolume", off: 0x130, kind: Kind::F32 },
    Field { key: "VoiceAudioVolume", off: 0x134, kind: Kind::F32 },
    Field { key: "CharacterAudioVolume", off: 0x138, kind: Kind::F32 },
    Field { key: "UIScaling", off: 0x13c, kind: Kind::F32 },
    Field { key: "UIQuickbarScaling", off: 0x140, kind: Kind::F32 },
    Field { key: "CameraShakeScale", off: 0x144, kind: Kind::F32 },
    Field { key: "bThirdPersonPlayer", off: 0x149, kind: Kind::Bool },
    Field { key: "TrueSkyQuality", off: 0x14c, kind: Kind::F32 },
    Field { key: "FOVMultiplier", off: 0x150, kind: Kind::F32 },
    Field { key: "GroundClutterDensity", off: 0x154, kind: Kind::F32 },
    Field { key: "bFilmGrain", off: 0x158, kind: Kind::Bool },
    Field { key: "bMotionBlur", off: 0x159, kind: Kind::Bool },
    Field { key: "LookLeftRightSensitivity", off: 0x16c, kind: Kind::F32 },
    Field { key: "LookUpDownSensitivity", off: 0x170, kind: Kind::F32 },
    Field { key: "GraphicsQuality", off: 0x174, kind: Kind::I32 },
    Field { key: "LODScalar", off: 0x198, kind: Kind::F32 },
    Field { key: "bUseDistanceFieldAmbientOcclusion", off: 0x15a, kind: Kind::Bool },
    Field { key: "bUseSSAO", off: 0x15b, kind: Kind::Bool },
    Field { key: "bCameraViewBob", off: 0x15d, kind: Kind::Bool },
    Field { key: "bInvertLookY", off: 0x15e, kind: Kind::Bool },
];

/// Client-friendly aliases accepted by `SettingsSet` (canonical key is what `SettingsGet`
/// returns).
const ALIASES: &[(&str, &str)] = &[
    ("WindowMode", "FullscreenMode"),
    ("FOV", "FOVMultiplier"),
    ("ResolutionX", "ResolutionSizeX"),
    ("ResolutionY", "ResolutionSizeY"),
    ("SensitivityX", "LookLeftRightSensitivity"),
    ("SensitivityY", "LookUpDownSensitivity"),
];

type GetUserSettings = unsafe extern "system" fn() -> *mut c_void;
type ApplySettings = unsafe extern "system" fn(*mut c_void, bool);
type SaveSettings = unsafe extern "system" fn(*mut c_void);

pub const SYM_GET_USER_SETTINGS: &str = "?GetUserSettings@UShooterGameUserSettings@@SAPEAV1@XZ";
pub const SYM_APPLY_SETTINGS: &str = "?ApplySettings@UShooterGameUserSettings@@UEAAX_N@Z";
pub const SYM_SAVE_SETTINGS: &str = "?SaveSettings@UShooterGameUserSettings@@UEAAXXZ";

fn user_settings() -> Option<*mut c_void> {
    let f: GetUserSettings = unsafe { game_toolkit::call::transmute_addr(crate::ue::sym(SYM_GET_USER_SETTINGS)?) };
    let p = unsafe { f() };
    (!p.is_null()).then_some(p)
}

fn read_field(base: *const u8, f: &Field) -> String {
    unsafe {
        match f.kind {
            Kind::U32 => format!("{}", *base.byte_add(f.off).cast::<u32>()),
            Kind::I32 => format!("{}", *base.byte_add(f.off).cast::<i32>()),
            Kind::F32 => format_value_f32(*base.byte_add(f.off).cast::<f32>()),
            Kind::Bool => {
                if *base.byte_add(f.off) != 0 { "true".into() } else { "false".into() }
            }
        }
    }
}

pub fn format_value_f32(v: f32) -> String {
    if v == v.trunc() && v.abs() < 1e9 {
        format!("{}", v as i32)
    } else {
        format!("{v:.4}").trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn write_field(base: *mut u8, f: &Field, value: &str) -> Result<(), String> {
    unsafe {
        match f.kind {
            Kind::U32 => {
                let v: u32 = value.trim().parse().map_err(|_| format!("{}: expected a whole number, got '{value}'", f.key))?;
                *base.byte_add(f.off).cast::<u32>() = v;
            }
            Kind::I32 => {
                let v: i32 = value.trim().parse().map_err(|_| format!("{}: expected a whole number, got '{value}'", f.key))?;
                *base.byte_add(f.off).cast::<i32>() = v;
            }
            Kind::F32 => {
                let v: f32 = value.trim().parse().map_err(|_| format!("{}: expected a number, got '{value}'", f.key))?;
                *base.byte_add(f.off).cast::<f32>() = v;
            }
            Kind::Bool => {
                let v = parse_bool(value).ok_or_else(|| format!("{}: expected true/false, got '{value}'", f.key))?;
                *base.byte_add(f.off) = u8::from(v);
            }
        }
    }
    Ok(())
}

pub fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Resolves a client key (field name or alias, case-insensitive) to its field.
pub fn find_field(key: &str) -> Option<&'static Field> {
    if let Some(f) = FIELDS.iter().find(|f| f.key.eq_ignore_ascii_case(key.trim())) {
        return Some(f);
    }
    let alias = ALIASES.iter().find(|(a, _)| a.eq_ignore_ascii_case(key.trim()))?;
    FIELDS.iter().find(|f| f.key == alias.1)
}

pub fn settings_get() -> AgentResponse {
    let Some(s) = user_settings() else {
        return AgentResponse::err("game user settings are not available yet (still loading?)");
    };
    let pairs: Vec<(String, String)> = FIELDS.iter().map(|f| (f.key.into(), read_field(s.cast_const().cast::<u8>(), f))).collect();
    let mut r = AgentResponse::ok();
    r.settings = Some(pairs);
    r
}

pub fn settings_set(values: &[(String, String)]) -> AgentResponse {
    let Some(s) = user_settings() else {
        return AgentResponse::err("game user settings are not available yet (still loading?)");
    };
    // Validate every key first: an unknown key changes nothing.
    let mut resolved: Vec<(&Field, &str)> = Vec::with_capacity(values.len());
    for (k, v) in values {
        match find_field(k) {
            Some(f) => resolved.push((f, v.as_str())),
            None => {
                let known: Vec<&str> = FIELDS.iter().map(|f| f.key).collect();
                return AgentResponse::err(format!("unknown setting '{k}'; known keys: {}", known.join(", ")));
            }
        }
    }
    for (f, v) in &resolved {
        if let Err(e) = write_field(s.cast::<u8>(), f, v) {
            return AgentResponse::err(e);
        }
    }
    if let Some(apply) = crate::ue::sym(SYM_APPLY_SETTINGS) {
        let f: ApplySettings = unsafe { game_toolkit::call::transmute_addr(apply) };
        unsafe { f(s, true) };
    }
    if let Some(save) = crate::ue::sym(SYM_SAVE_SETTINGS) {
        let f: SaveSettings = unsafe { game_toolkit::call::transmute_addr(save) };
        unsafe { f(s) };
    }
    let mut r = AgentResponse::ok();
    let names: Vec<&str> = resolved.iter().map(|(f, _)| f.key).collect();
    r.text = Some(format!("applied and saved: {}", names.join(", ")));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_case_resolve_to_fields() {
        assert_eq!(find_field("FOV").unwrap().key, "FOVMultiplier");
        assert_eq!(find_field("windowmode").unwrap().key, "FullscreenMode");
        assert_eq!(find_field("ResolutionSizeX").unwrap().off, 0x100);
        assert!(find_field("NoSuchKey").is_none());
    }

    #[test]
    fn field_table_offsets_match_pdb_dump() {
        // UShooterGameUserSettings / UGameUserSettings classes, ShooterGame.pdb 2026-12-12.
        let at = |k: &str| FIELDS.iter().find(|f| f.key == k).unwrap().off;
        assert_eq!(at("ResolutionSizeX"), 0x100);
        assert_eq!(at("FullscreenMode"), 0x11c);
        assert_eq!(at("FOVMultiplier"), 0x150);
        assert_eq!(at("LookLeftRightSensitivity"), 0x16c);
        assert_eq!(at("GraphicsQuality"), 0x174);
        assert_eq!(at("bUseVSync"), 0x28);
        // Every offset is inside the 592-byte UShooterGameUserSettings object.
        assert!(FIELDS.iter().all(|f| f.off < 592));
    }

    #[test]
    fn value_format_and_parse_roundtrip() {
        assert_eq!(format_value_f32(90.0), "90");
        assert_eq!(format_value_f32(1.25), "1.25");
        assert_eq!(parse_bool("TRUE"), Some(true));
        assert_eq!(parse_bool("off"), Some(false));
        assert_eq!(parse_bool("maybe"), None);
    }

    #[test]
    fn write_then_read_roundtrip_per_kind() {
        let mut buf = [0u8; 592];
        let base = buf.as_mut_ptr();
        let w = |k: &str, v: &str| write_field(base, find_field(k).unwrap(), v).unwrap();
        let r = |k: &str| read_field(base.cast_const(), find_field(k).unwrap());
        w("ResolutionSizeX", "2560");
        w("WindowPosX", "-12");
        w("FOVMultiplier", "1.25");
        w("bUseVSync", "true");
        assert_eq!(r("ResolutionSizeX"), "2560");
        assert_eq!(r("WindowPosX"), "-12");
        assert_eq!(r("FOVMultiplier"), "1.25");
        assert_eq!(r("bUseVSync"), "true");
        assert!(write_field(base, find_field("FOV").unwrap(), "wide").is_err());
    }
}
