//! Generates the Rust side of the game's renderer interface from the PDB: every slot of
//! both GDynamicRHI tables with its name, C++ signature and a Win64 function type.
//! Generated at build time from the installed game, so a patch regenerates it.
use crate::types::{Types, VMethod};
use pdb::{TypeData, TypeIndex};
use std::fmt::Write;

/// One method table of the final RHI class: the class chain that fills it.
pub struct Table {
    pub rust_name: &'static str,
    pub classes: &'static [&'static str],
}

pub const RHI_CLASS: &str = "FD3D11DynamicRHI";
pub const TABLES: [Table; 2] = [
    Table { rust_name: "dynamic_rhi", classes: &["FDynamicRHI", "FD3D11DynamicRHI"] },
    Table { rust_name: "command_context", classes: &["IRHIComputeContext", "IRHICommandContext"] },
];

pub fn slots(t: &Types, table: &Table) -> Result<Vec<VMethod>, String> {
    let mut all: Vec<VMethod> = vec![];
    for c in table.classes {
        let idx = t.def(c).ok_or_else(|| format!("class {c} not in PDB"))?;
        all.extend(t.introduced_virtuals(idx));
    }
    // The destructor shows up twice in slot 0 (~X and the compiler's __vecDelDtor);
    // the table holds the latter.
    all.sort_by_key(|m| (m.slot, !m.name.starts_with("__vecDelDtor")));
    all.dedup_by_key(|m| m.slot);
    for (i, m) in all.iter().enumerate() {
        if m.slot as usize != i {
            return Err(format!("{}: gap before slot {} ({})", table.rust_name, m.slot, m.name));
        }
    }
    Ok(all)
}

fn is_udt(t: &Types, i: TypeIndex) -> bool {
    match t.get(t.resolve(i)) {
        Some(TypeData::Class(_)) | Some(TypeData::Union(_)) => true,
        Some(TypeData::Modifier(m)) => is_udt(t, m.underlying_type),
        _ => false,
    }
}

/// How a value of this type travels in a Win64 call.
fn abi(t: &Types, i: TypeIndex) -> String {
    use pdb::PrimitiveKind as K;
    match t.get(t.resolve(i)) {
        Some(TypeData::Primitive(p)) if p.indirection.is_some() => "*mut c_void".into(),
        Some(TypeData::Primitive(p)) => match p.kind {
            K::Void => "()",
            K::Bool8 => "u8",
            K::Char | K::RChar | K::I8 => "i8",
            K::UChar | K::U8 => "u8",
            K::Short | K::I16 => "i16",
            K::UShort | K::U16 | K::WChar | K::RChar16 => "u16",
            K::Long | K::I32 | K::HRESULT => "i32",
            K::ULong | K::U32 | K::RChar32 | K::Bool32 => "u32",
            K::Quad | K::I64 => "i64",
            K::UQuad | K::U64 => "u64",
            K::F32 => "f32",
            K::F64 => "f64",
            _ => "u64",
        }
        .into(),
        Some(TypeData::Pointer(_)) => "*mut c_void".into(),
        Some(TypeData::Modifier(m)) => abi(t, m.underlying_type),
        Some(TypeData::Enumeration(e)) => abi(t, e.underlying_type),
        // Win64 passes 1/2/4/8-byte aggregates in a register, anything else as a
        // pointer to a caller-owned copy.
        Some(TypeData::Class(_)) | Some(TypeData::Union(_)) => match t.size(i) {
            Some(1) => "u8",
            Some(2) => "u16",
            Some(4) => "u32",
            Some(8) => "u64",
            _ => "*const c_void",
        }
        .into(),
        _ => "u64".into(),
    }
}

fn ident(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

/// Virtual methods the benchmark calls on the client's player controller, as (class
/// that declares it, method). Field offsets are read at runtime from the PDB of the exe
/// the DLL is in, because the benchmark also runs in server builds this DLL wasn't
/// built against.
pub const GAME_VIRTUALS: [(&str, &str); 3] =
    [("UEngine", "Tick"), ("APlayerController", "ConsoleCommand"), ("AController", "SetControlRotation")];

/// Client fields the DLL reads in normal play, emitted as byte offsets so nothing parses
/// the PDB's type stream on the game thread (that cost 0.7 s at the menu).
pub const GAME_FIELDS: &[(&str, &str)] = &[
    ("AController", "Pawn"),
    ("AController", "ControlRotation"),
    ("AActor", "RootComponent"),
    ("USceneComponent", "RelativeLocation"),
    ("USceneComponent", "RelativeRotation"),
    ("AController", "PlayerState"),
    ("AShooterPlayerState", "MyPlayerData"),
    ("APlayerController", "Player"),
    ("APlayerController", "NetConnection"),
    ("UPlayer", "CurrentNetSpeed"),
    ("UPlayer", "ConfiguredInternetSpeed"),
    ("UPlayer", "ConfiguredLanSpeed"),
    ("ULocalPlayer", "PasswordToEnter"),
    ("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName"),
    ("UEngine", "GameViewport"),
    ("UGameViewportClient", "ViewportConsole"),
    ("USceneComponent", "ComponentToWorld"),
    ("APlayerState", "PlayerName"),
    // Pings, HUD toast, custom minimap/full-map, and live world HUD widgets.
    ("AHUD", "Canvas"),
    ("AHUD", "PlayerOwner"),
    ("AShooterHUD", "BigFont"),
    ("AShooterHUD", "NormalFont"),
    ("AShooterHUD", "SmallFont"),
    ("AShooterHUD", "ShadowedFont"),
    ("AShooterHUD", "CurrentOpenedInventory"),
    ("AShooterHUD", "CurrentlyOpenedHubUI"),
    ("AShooterHUD", "bChatVisible"),
    ("AShooterHUD", "CurrentRadialSelector"),
    ("UCanvas", "DrawColor"),
    ("UCanvas", "ClipX"),
    ("UCanvas", "ClipY"),
    ("UCanvas", "Canvas"),
    ("UCanvas", "SceneView"),
    ("UCanvas", "ViewProjectionMatrix"),
    ("APlayerController", "bShowMouseCursor"),
    ("APlayerController", "PlayerCameraManager"),
    ("AShooterCharacter", "bIsRiding"),
    ("AShooterCharacter", "RidingDino"),
    ("UWorld", "GameState"),
    ("AShooterGameState", "DayNumber"),
    ("ADayCycleManager", "CurrentTime"),
    ("ADayCycleManager", "DayTimeStart"),
    ("ADayCycleManager", "DayTimeEnd"),
    ("ADayCycleManager", "bIsRaining"),
    ("ABiomeZoneVolume", "BiomeZoneName"),
    ("APrimalWorldSettings", "bOverrideLongitudeAndLatitude"),
    ("APrimalWorldSettings", "LongitudeScale"),
    ("APrimalWorldSettings", "LatitudeScale"),
    ("APrimalWorldSettings", "LongitudeOrigin"),
    ("APrimalWorldSettings", "LatitudeOrigin"),
    ("APrimalWorldSettings", "OverrideUIMapTextureFilled"),
    ("APrimalWorldSettings", "OverrideUIMapTextureEmpty"),
    ("APrimalWorldSettings", "OverrideWeaponMapTextureFilled"),
    ("APrimalWorldSettings", "OverrideUIMapTextureSmall"),
    ("UTexture", "Resource"),
    ("UObjectBase", "ObjectFlags"),
    ("APlayerState", "UniqueId"),
    ("FUniqueNetIdSteamOrEOS", "UniqueIdAsUint64"),
    ("AShooterPlayerState", "MyTribeData"),
    ("FTribeData", "TribeID"),
    // The bench's `attack` step: a creature's team, size and health as replicated.
    ("AActor", "TargetingTeam"),
    ("AActor", "Role"),
    ("ACharacter", "Mesh"),
    ("USkinnedMeshComponent", "SpaceBases"),
    ("USceneComponent", "RelativeScale3D"),
    ("ACharacter", "CapsuleComponent"),
    ("UCapsuleComponent", "CapsuleRadius"),
    ("UCapsuleComponent", "CapsuleHalfHeight"),
    ("APrimalCharacter", "MyCharacterStatusComponent"),
    ("APrimalCharacter", "ReplicatedCurrentHealth"),
    ("APrimalCharacter", "LastRunningTime"),
    ("UPrimalCharacterStatusComponent", "ReplicatedCurrentStatusValues"),
    ("AShooterCharacter", "CurrentWeapon"),
    ("AShooterWeapon", "CurrentAmmoInClip"),
    ("AShooterWeapon", "CurrentAmmo"),
    ("AShooterWeapon", "CurrentState"),
    ("AShooterWeapon", "bPendingReload"),
    ("AShooterWeapon", "bClientAlreadyReloaded"),
    ("AShooterWeapon", "bClientTriggersHandleFiring"),
    ("AShooterWeapon", "bWantsToAutoReload"),
    ("AShooterWeapon", "AutoReloadTimer"),
    ("AShooterWeapon", "LastFireTime"),
    ("AShooterWeapon", "bIsEquipped"),
    ("ACharacter", "CharacterMovement"),
    ("AShooterWeapon", "bIsInMeleeSwing"),
    ("AShooterWeapon", "bBPDoClientCheckCanFire"),
    ("AShooterWeapon", "bCanFire"),
    ("UCharacterMovementComponent", "MovementMode"),
    ("APrimalCharacter", "MyInventoryComponent"),
    ("UPrimalInventoryComponent", "InventoryItems"),
    ("UPrimalItem", "ItemID"),
    ("AShooterWeapon", "AssociatedPrimalItem"),
    // v2 Map / HUD / Death Waypoint / Beds / Social / 3D Inspect bindings.
    ("AShooterHUD", "DeathIcon"),
    ("AShooterPlayerController", "LastDeathLocation"),
    ("AShooterPlayerController", "LastDeathTime"),
    ("AShooterPlayerController", "LastDeathPrimalCharacter"),
    ("AShooterPlayerController", "SpawnAtBed"),
    ("AShooterPlayerController", "bIsFastTravelling"),
    ("AShooterPlayerController", "LinkedPlayerID"),
    ("ABasePlayerController", "bCheatEnabled"),
    ("AShooterPlayerState", "CachedSpawnPointInfos"),
    ("AShooterGameState", "NetworkTime"),
    ("APrimalCharacter", "MountedDino"),
    ("APrimalCharacter", "CarryingDino"),
    ("APrimalCharacter", "DescriptiveName"),
    ("APrimalCharacter", "ReplicatedMaxHealth"),
    ("AShooterCharacter", "LinkedPlayerDataID"),
    ("APrimalStructureItemContainer", "DeathCacheCharacterID"),
    ("APrimalStructureItemContainer", "DeathCacheCreationTime"),
    ("UPrimalInventoryComponent", "EquippedItems"),
    ("UPrimalInventoryComponent", "ItemSlots"),
    ("UPrimalItem", "MyEquipmentType"),
    ("UPrimalItem", "SlotIndex"),
    ("UPrimalItem", "ItemRating"),
    ("UPrimalItem", "CustomItemName"),
    ("UPrimalItem", "ItemQualityIndex"),
    ("UPrimalItem", "DescriptiveNameBase"),
    ("UPrimalItem", "ItemDurability"),
    ("UPrimalItem", "ItemIcon"),
    ("UPrimalItem", "ItemQuantity"),
    ("UPreviewImage", "PreviewScene"),
    ("UPreviewImage", "FOV"),
    ("UPreviewImage", "RenderTarget"),
    ("UPreviewImage", "CameraLocation"),
    ("UPreviewImage", "CameraRotation"),
    ("UPreviewImage", "PreviewMesh"),
    ("UPreviewImage", "PreviewWorld"),
    ("UPreviewImage", "CaptureComponent"),
];

/// Vtable slots of the game classes the benchmark calls, named `Class_member`, and the
/// offsets of [`GAME_FIELDS`] in `field`. Free of other generated code so offline checks
/// can include it.
pub fn generate_game(t: &Types) -> Result<String, String> {
    let mut o = String::from("// Generated by arkpdb from ShooterGame.pdb. Do not edit.\n#[allow(non_upper_case_globals)]\npub mod slot {\n");
    for (class, name) in GAME_VIRTUALS {
        let c = t.def(class).ok_or_else(|| format!("class {class} not in PDB"))?;
        let m: Vec<VMethod> = t.introduced_virtuals(c).into_iter().filter(|m| m.name == name).collect();
        let [m] = &m[..] else { return Err(format!("{class}::{name}: {} virtual declarations, want 1", m.len())) };
        writeln!(o, "    pub const {class}_{name}: usize = {};", m.slot).unwrap();
    }
    o += "}\n#[allow(non_upper_case_globals)]\npub mod field {\n";
    for &(class, name) in GAME_FIELDS {
        let c = t.def(class).ok_or_else(|| format!("class {class} not in PDB"))?;
        let f = t.fields(c).into_iter().find(|f| f.name == name).ok_or_else(|| format!("no field {class}::{name}"))?;
        writeln!(o, "    pub const {class}_{name}: usize = {};", f.offset).unwrap();
        // A bitfield also gets its mask within the 32-bit word at that offset.
        if let Some(TypeData::Bitfield(b)) = t.get(f.ty) {
            writeln!(o, "    pub const {class}_{name}_MASK: u32 = {:#x};", ((1u64 << b.length) - 1) << b.position).unwrap();
        }
    }
    o += "}\n";
    Ok(o)
}

pub fn generate(t: &Types) -> Result<String, String> {
    let mut o = String::new();
    let w = &mut o;
    writeln!(w, "// Generated by arkpdb from ShooterGame.pdb. Do not edit.").unwrap();
    writeln!(w, "use core::ffi::c_void;").unwrap();
    writeln!(w, "pub struct Slot {{ pub index: usize, pub name: &'static str, pub signature: &'static str }}").unwrap();
    let rhi = t.def(RHI_CLASS).ok_or("RHI class missing")?;
    let bases = t.bases(rhi);
    for table in &TABLES {
        let s = slots(t, table)?;
        let base_class = t.def(table.classes[0]).unwrap();
        let offset = bases
            .iter()
            .find(|(_, b)| *b == base_class || t.bases(*b).iter().any(|(_, bb)| *bb == base_class))
            .map(|(o, _)| *o)
            .unwrap_or(0);
        writeln!(w, "\npub mod {} {{", table.rust_name).unwrap();
        writeln!(w, "    use super::*;").unwrap();
        writeln!(w, "    /// Byte offset of this table's vptr inside the RHI object.").unwrap();
        writeln!(w, "    pub const VPTR_OFFSET: usize = {offset};").unwrap();
        writeln!(w, "    pub const SLOTS: usize = {};", s.len()).unwrap();
        let mut seen = std::collections::HashMap::<String, u32>::new();
        let mut names = vec![];
        for m in &s {
            let base = ident(&m.name);
            let n = seen.entry(base.clone()).or_default();
            *n += 1;
            names.push(if *n == 1 { base } else { format!("{base}_{}", n) });
        }
        writeln!(w, "    pub static TABLE: [Slot; SLOTS] = [").unwrap();
        for (m, n) in s.iter().zip(&names) {
            let args: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
            let sig = format!("{} {}({})", t.name(m.ret), m.name, args.join(", "));
            writeln!(w, "        Slot {{ index: {}, name: {n:?}, signature: {sig:?} }},", m.slot).unwrap();
        }
        writeln!(w, "    ];").unwrap();
        writeln!(w, "    pub mod slot {{").unwrap();
        for (m, n) in s.iter().zip(&names) {
            writeln!(w, "        #[allow(non_upper_case_globals)] pub const {n}: usize = {};", m.slot).unwrap();
        }
        writeln!(w, "    }}").unwrap();
        writeln!(w, "    /// Win64 function types: `this` first, then the hidden return pointer when").unwrap();
        writeln!(w, "    /// the method returns a class by value, then the arguments.").unwrap();
        writeln!(w, "    pub mod sig {{").unwrap();
        writeln!(w, "        use super::super::*;").unwrap();
        for (m, n) in s.iter().zip(&names) {
            let mut params = vec!["this: *mut c_void".to_string()];
            let ret = if is_udt(t, m.ret) {
                params.push("ret: *mut c_void".into());
                " -> *mut c_void".to_string()
            } else {
                match abi(t, m.ret).as_str() {
                    "()" => String::new(),
                    r => format!(" -> {r}"),
                }
            };
            for (k, &a) in m.args.iter().enumerate() {
                params.push(format!("a{k}: {}", abi(t, a)));
            }
            writeln!(
                w,
                "        #[allow(non_camel_case_types)] pub type {n} = unsafe extern \"system\" fn({}){ret};",
                params.join(", ")
            )
            .unwrap();
        }
        writeln!(w, "    }}").unwrap();
        // One wrapper per slot with the slot's exact signature: tells the hooks layer a
        // call started and ended, and forwards to whatever the slot holds underneath.
        writeln!(w, "    pub mod wrap {{").unwrap();
        writeln!(w, "        use super::super::*;").unwrap();
        writeln!(w, "        const TABLE: usize = {};", if table.rust_name == "dynamic_rhi" { 0 } else { 1 }).unwrap();
        for (m, n) in s.iter().zip(&names) {
            let mut params = vec!["this: *mut c_void".to_string()];
            let mut call = vec!["this".to_string()];
            let ret = if is_udt(t, m.ret) {
                params.push("ret: *mut c_void".into());
                call.push("ret".into());
                " -> *mut c_void".to_string()
            } else {
                match abi(t, m.ret).as_str() {
                    "()" => String::new(),
                    r => format!(" -> {r}"),
                }
            };
            for (k, &a) in m.args.iter().enumerate() {
                params.push(format!("a{k}: {}", abi(t, a)));
                call.push(format!("a{k}"));
            }
            let first = if m.args.is_empty() { "core::ptr::null_mut()".to_string() } else { "a0 as *mut c_void".to_string() };
            let first = if m.args.first().is_some_and(|&a| !abi(t, a).starts_with('*')) { "core::ptr::null_mut()".into() } else { first };
            writeln!(
                w,
                "        #[allow(non_snake_case)] pub unsafe extern \"system\" fn {n}({}){ret} {{\n            let t = crate::hooks::enter(TABLE, {slot}, {first});\n            let f: super::sig::{n} = unsafe {{ core::mem::transmute(crate::hooks::original(TABLE, {slot})) }};\n            let r = unsafe {{ f({}) }};\n            crate::hooks::leave(TABLE, {slot}, t);\n            r\n        }}",
                params.join(", "),
                call.join(", "),
                slot = m.slot
            )
            .unwrap();
        }
        writeln!(w, "        pub fn all() -> [usize; super::SLOTS] {{ [").unwrap();
        for n in &names {
            writeln!(w, "            {n} as *const () as usize,").unwrap();
        }
        writeln!(w, "        ] }}").unwrap();
        writeln!(w, "    }}").unwrap();
        writeln!(w, "}}").unwrap();
    }
    Ok(o)
}
