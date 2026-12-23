//! Joining a modded server from Tiny: answer ASE's mod-identity lookup from the local
//! `Content/Mods/<id>.mod` when Steam can't (Stage 24.11).
//!
//! Why (ShooterGame.pdb + exe, 2026-12-13): `UEngine::TickWorldTravel` (0x2d7b9a0)
//! walks the pending game's needed mods (`TArray<FModInfo>` at +0xd0), asks the
//! subsystem `ConvertIdToModInfo(id, local)` (composite vtable slot 3 ->
//! `FSteamWorkshop::ConvertIdToModInfo` 0x3aa9570) and compares the 16-byte
//! `FModInfo::GUID` (+0x1c) with the server's; any difference broadcasts
//! `ENetworkFailure::ModMisMatch` (11) with "Title: %s" (+0xb99..+0xbfe).
//! `FSteamWorkshop::ConvertIdToModInfo` only fills `local` from an `Items` entry
//! whose `IsSubscribedInSteam(id)` (0x3aab760) is true, and that asks Steam's
//! `UGC_GetSubscribedItems`. With ARK uninstalled in Steam (Tiny) Steam lists no
//! items for app 346110, so `local` stays zeroed and every server mod "mismatches"
//! even though the files on disk are byte-identical to the server's.
//!
//! Fix: detour it. Stock first; when stock finds nothing and the mod is complete
//! on disk (`ready::complete_local_mod_in`), fill `Id`, `Version`, `GUID` and
//! `ModType` from the `.mod` metadata, the same `Version`/`GUID` strings the
//! server's own `.mod` carries. `Title` (an FString the caller owns) is left as
//! stock left it.
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use game_toolkit::call::{GameFn, OrigSlot};
use game_toolkit::ptr::GamePtr;

const SYM: &str = "?ConvertIdToModInfo@FSteamWorkshop@@QEAA_N_KAEAVFModInfo@@@Z";
/// mov [rsp+10h],rbx; mov [rsp+18h],rsi; mov [rsp+20h],rdi - read from the shipping exe at 0x3aa9570.
const PROLOGUE: [u8; 15] = [0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20];
/// `FModInfo` (PDB): Id u64 +0x0, Title FString +0x8, Version u8 +0x18, GUID FGuid +0x1c, ModType i32 +0x2c.
const OFF_ID: usize = 0x00;
const OFF_VERSION: usize = 0x18;
const OFF_GUID: usize = 0x1c;
const OFF_MOD_TYPE: usize = 0x2c;
/// Marker before the `.mod` key/value metadata (bytes 33 ff 22 ff).
const META_MAGIC: u32 = 0xff22_ff33;

type ConvertFn = unsafe extern "system" fn(*mut c_void, u64, *mut u8) -> bool;
static ORIG: OrigSlot<ConvertFn> = OrigSlot::new();
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Identity ASE compares when joining, as read from a `.mod` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModIdentity {
    pub id: u64,
    pub version: u8,
    pub guid: [u32; 4],
    pub mod_type: i32,
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    }
    fn fstring(&mut self) -> Option<String> {
        let len = self.u32()? as i32;
        if len >= 0 {
            let s = self.take(len as usize)?;
            Some(String::from_utf8_lossy(s.strip_suffix(&[0]).unwrap_or(s)).into_owned())
        } else {
            let s = self.take(len.unsigned_abs() as usize * 2)?;
            let w: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some(String::from_utf16_lossy(w.strip_suffix(&[0]).unwrap_or(&w)))
        }
    }
}

/// UE `FGuid` from its 32-hex-digit form (`EGuidFormats::Digits`): A, B, C, D.
fn parse_guid(s: &str) -> Option<[u32; 4]> {
    let s = s.trim();
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut g = [0u32; 4];
    for (i, part) in g.iter_mut().enumerate() {
        *part = u32::from_str_radix(&s[i * 8..i * 8 + 8], 16).ok()?;
    }
    Some(g)
}

/// Parses `<id>.mod`: u64 id, FString name, FString path, i32 map count + map
/// FStrings, magic `33 ff 22 ff`, u32 format, u8, u32 pair count, then key/value
/// FStrings (`ModType`, `Version`, `GUID`, ...). `None` without a valid GUID.
pub fn parse_dot_mod(bytes: &[u8]) -> Option<ModIdentity> {
    let mut r = Reader { b: bytes, at: 0 };
    let id = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
    r.fstring()?;
    r.fstring()?;
    let maps = r.u32()?;
    if maps > 1024 {
        return None;
    }
    for _ in 0..maps {
        r.fstring()?;
    }
    if r.u32()? != META_MAGIC {
        return None;
    }
    r.u32()?;
    r.take(1)?;
    let pairs = r.u32()?;
    if pairs > 1024 {
        return None;
    }
    let (mut version, mut guid, mut mod_type) = (0u8, None, 0i32);
    for _ in 0..pairs {
        let (k, v) = (r.fstring()?, r.fstring()?);
        match k.as_str() {
            "Version" => version = v.trim().parse().unwrap_or(0),
            "GUID" => guid = parse_guid(&v),
            "ModType" => mod_type = v.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    Some(ModIdentity { id, version, guid: guid?, mod_type })
}

fn local_identity(id: u64) -> Option<ModIdentity> {
    let dir = super::mods_dir()?;
    if !super::ready::complete_local_mod_in(&dir, id) {
        return None;
    }
    let m = parse_dot_mod(&std::fs::read(dir.join(format!("{id}.mod"))).ok()?)?;
    (m.id == id).then_some(m)
}

/// 32-hex-digit form of an `FGuid`, as the `.mod` file's `GUID` string writes it.
fn guid_hex(g: [u32; 4]) -> String {
    format!("{:08X}{:08X}{:08X}{:08X}", g[0], g[1], g[2], g[3])
}

/// One line per lookup, so a "Mod Version Mismatch" names its mod and both sides
/// (Stage 54: a launch on an older payload that never filled the GUID logged nothing).
pub fn lookup_line(id: u64, stock: bool, before: (u8, [u32; 4]), filled: bool, after: (u8, [u32; 4]), payload: u64) -> String {
    let verdict = if after.1 == [0; 4] { "MISMATCH (client GUID zero)" } else if filled { "local .mod" } else { "Steam" };
    format!(
        "modsync: ConvertIdToModInfo({id}) stock={stock} stock v{} {} local_fill={filled} -> v{} {} [{verdict}, payload v{}]",
        before.0,
        guid_hex(before.1),
        after.0,
        guid_hex(after.1),
        payload,
    )
}

unsafe extern "system" fn convert_hook(workshop: *mut c_void, id: u64, out: *mut u8) -> bool {
    let stock = ORIG.load().is_some_and(|f| unsafe { f(workshop, id, out) });
    let Some(gp) = GamePtr::<u8>::from_ptr(out) else { return stock };
    let read = || -> (u8, [u32; 4]) {
        (gp.read_at::<u8>(OFF_VERSION).unwrap_or(0), std::array::from_fn(|i| gp.read_at::<u32>(OFF_GUID + i * 4).unwrap_or(0)))
    };
    let before = read();
    // Stock can also return true from an `Items` entry whose metadata was never loaded
    // (GUID still zero): the server's GUID is never zero, so that is a mismatch too.
    let local = if !stock || before.1 == [0; 4] { local_identity(id) } else { None };
    let filled = local.is_some_and(|m| {
        gp.write_at(OFF_ID, m.id)
            && gp.write_at(OFF_VERSION, m.version)
            && gp.write_at(OFF_MOD_TYPE, m.mod_type)
            && m.guid.iter().enumerate().all(|(i, part)| gp.write_at(OFF_GUID + i * 4, *part))
    });
    // Called once per server mod per join (TickWorldTravel), so every lookup is logged.
    crate::log(&lookup_line(id, stock, before, filled, read(), crate::host::payload_version()));
    stock || filled
}

/// Hooks the join mod check: this `ConvertIdToModInfo` answer plus [`super::rejoin`].
pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-nomodready") || crate::bench::skips_player_hooks() {
        return;
    }
    super::rejoin::install();
    if super::anon::ark_installed_in_steam() {
        super::builtin_mods::install_steam_hooks();
    }
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(addr) = crate::ue::sym(SYM).filter(|a| GameFn::<ConvertFn>::from_addr(*a).is_some()) else {
        crate::log("modsync: ConvertIdToModInfo symbol missing; join mod check stays stock");
        return;
    };
    let replacement = game_toolkit::call::fn_addr(convert_hook as ConvertFn);
    match unsafe { crate::host::hook_detour(addr, &PROLOGUE, replacement, ORIG.slot()) } {
        Ok(orig) if orig != 0 && ORIG.load().is_some() => {
            crate::log("modsync: ConvertIdToModInfo hooked (local mods answer the join mod check)")
        }
        Ok(_) | Err(_) => {
            HOOKED.store(false, Ordering::Release);
            crate::log("modsync: ConvertIdToModInfo hook failed; join mod check stays stock");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Content/Mods/1428596566.mod` (Auto Engrams!) from Jon's Tiny install, 2026-12-13.
    const AUTO_ENGRAMS: &str = "56a72655000000000e0000004175746f20456e6772616d7321002d0000002e2e2f2e2e2f2e2e2f53686f6f74657247616d652f436f6e74656e742f4d6f64732f3134323835393635363600010000000c0000004175746f456e6772616d730033ff22ff020000000105000000080000004d6f6454797065000200000031001100000047616d654d6f644261736541737365740005000000544f444f000f0000005072696d616c47616d654461746100350000002f47616d652f4d6f64732f4175746f456e6772616d732f5072696d616c47616d65446174615f42505f4175746f456e6772616d73000800000056657273696f6e0002000000320005000000475549440021000000334239383131453434323637334138333543464642344142413936443138364400";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn dot_mod(id: u64, name: &str, pairs: &[(&str, &str)]) -> Vec<u8> {
        let mut b = id.to_le_bytes().to_vec();
        let fs = |b: &mut Vec<u8>, s: &str| {
            b.extend(((s.len() + 1) as u32).to_le_bytes());
            b.extend(s.as_bytes());
            b.push(0);
        };
        fs(&mut b, name);
        fs(&mut b, &format!("../../../ShooterGame/Content/Mods/{id}"));
        b.extend(1u32.to_le_bytes());
        fs(&mut b, "AutoEngrams");
        b.extend(META_MAGIC.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.push(1);
        b.extend((pairs.len() as u32).to_le_bytes());
        for (k, v) in pairs {
            fs(&mut b, k);
            fs(&mut b, v);
        }
        b
    }

    #[test]
    fn reads_version_guid_and_type_like_the_server() {
        let pairs = [("ModType", "1"), ("GameModBaseAsset", "TODO"), ("Version", "2"), ("GUID", "3B9811E442673A835CFFB4ABA96D186D")];
        // Client copy (named) and server copy (blank name) give the same identity.
        let client = parse_dot_mod(&dot_mod(1428596566, "Auto Engrams!", &pairs)).unwrap();
        let server = parse_dot_mod(&dot_mod(1428596566, "", &pairs)).unwrap();
        assert_eq!(client, server);
        assert_eq!(client.id, 1428596566);
        assert_eq!(client.version, 2);
        assert_eq!(client.mod_type, 1);
        assert_eq!(client.guid, [0x3B98_11E4, 0x4267_3A83, 0x5CFF_B4AB, 0xA96D_186D]);
    }

    #[test]
    fn real_client_file_matches_the_server_guid() {
        let m = parse_dot_mod(&hex(AUTO_ENGRAMS)).unwrap();
        assert_eq!((m.id, m.version, m.mod_type), (1428596566, 2, 1));
        // Same GUID string as /srv/ark/server/ShooterGame/Content/Mods/1428596566.mod.
        assert_eq!(m.guid, [0x3B98_11E4, 0x4267_3A83, 0x5CFF_B4AB, 0xA96D_186D]);
    }

    #[test]
    fn lookup_line_names_the_mod_both_sides_and_the_payload() {
        let guid = [0xE3E2_E416, 0x44CF_FFCC, 0x8E42_AA8B, 0x8D74_8948];
        let filled = lookup_line(731604991, true, (0, [0; 4]), true, (1, guid), 1014);
        assert_eq!(
            filled,
            "modsync: ConvertIdToModInfo(731604991) stock=true stock v0 00000000000000000000000000000000 local_fill=true -> v1 E3E2E41644CFFFCC8E42AA8B8D748948 [local .mod, payload v1014]"
        );
        // The v1013 path: stock says yes with a zero GUID and nothing fills it.
        assert!(lookup_line(731604991, true, (0, [0; 4]), false, (0, [0; 4]), 1013).ends_with("[MISMATCH (client GUID zero), payload v1013]"));
        assert!(lookup_line(7, true, (2, guid), false, (2, guid), 1014).contains("[Steam,"));
    }

    #[test]
    fn missing_or_bad_guid_or_magic_gives_none() {
        assert_eq!(parse_dot_mod(&dot_mod(7, "x", &[("Version", "2")])), None);
        assert_eq!(parse_dot_mod(&dot_mod(7, "x", &[("GUID", "nothex")])), None);
        let mut b = dot_mod(7, "x", &[("GUID", "3B9811E442673A835CFFB4ABA96D186D")]);
        let at = b.windows(4).position(|w| w == META_MAGIC.to_le_bytes()).unwrap();
        b[at] = 0;
        assert_eq!(parse_dot_mod(&b), None);
        assert_eq!(parse_dot_mod(&[1, 2, 3]), None);
    }
}
