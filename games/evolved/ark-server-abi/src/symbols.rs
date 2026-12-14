//! Names Linux server code addresses: `ShooterGameServer` functions from the symbol map
//! (`/srv/ark/ShooterGameServer.map`, one `addr size name` hex line each), a few functions the map
//! lacks (matched by `pdbscan linux`), and our own `.so` code through `dladdr`.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// `ShooterGameServer` `.text` (readelf: 0x648400 + 0x391930f); a return address outside it is not game code.
pub const EXE_TEXT: std::ops::Range<usize> = 0x64_8400..0x3f6_1710;

/// Functions the symbol map lacks, as `(start, size, name)`; each is the `pdbscan linux` match for
/// the Windows symbol through its vtable slot (score >= 66).
pub const UNMAPPED: &[(usize, usize, &str)] = &[
    (0xa02050, 0x80, "APrimalCharacter::FellOutOfWorld"),
    (0xa25d20, 0x540, "APrimalCharacter::Stasis"),
    (0xa9a170, 0x5a0, "APrimalDinoCharacter::Stasis"),
    (0xd8a590, 0xd60, "UShooterCharacterMovement::ResolvePenetrationImpl"),
    (0x1cd6240, 0x240, "UFunction::Invoke"),
    (0x1d334f0, 0x510, "UObject::CallFunction"),
    (0x251b470, 0x520, "AActor::Destroyed"),
    (0x251b9e0, 0x60, "AActor::FellOutOfWorld"),
    (0x2521550, 0x60, "AActor::Destroy"),
    (0x2523970, 0x280, "AActor::SetLifeSpan"),
    (0x2921310, 0x4e0, "FTimerManager::Tick"),
];

/// Parses symbol map text into `(start, size, name)` sorted by start.
pub fn parse_map(text: &str) -> Vec<(usize, usize, String)> {
    let mut v: Vec<(usize, usize, String)> = text
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            let start = usize::from_str_radix(it.next()?, 16).ok()?;
            let size = usize::from_str_radix(it.next()?, 16).ok()?;
            Some((start, size, it.next()?.trim().to_string()))
        })
        .collect();
    v.extend(UNMAPPED.iter().map(|&(a, s, n)| (a, s, n.to_string())));
    v.sort_by_key(|e| e.0);
    v
}

/// `name+0xoff` for `addr` inside a known function, else `None`.
pub fn lookup(map: &[(usize, usize, String)], addr: usize) -> Option<String> {
    let i = map.partition_point(|e| e.0 <= addr);
    let (start, size, name) = map.get(i.checked_sub(1)?)?;
    (addr < start + size).then(|| format!("{name}+{:#x}", addr - start))
}

static MAP: OnceLock<Vec<(usize, usize, String)>> = OnceLock::new();
static LOADING: AtomicBool = AtomicBool::new(false);

fn load() -> Vec<(usize, usize, String)> {
    parse_map(&std::fs::read_to_string(ark_contracts::paths::SERVER_SYMBOL_MAP).unwrap_or_default())
}

/// Loads the map on a background thread so a game-thread caller of [`name_ready`] never parses it.
pub fn preload() {
    if MAP.get().is_none() && !LOADING.swap(true, Ordering::AcqRel) {
        std::thread::spawn(|| {
            let _ = MAP.set(load());
        });
    }
}

/// Names `addr`, loading the map first if needed (profilers, offline tools).
pub fn name(addr: usize) -> String {
    describe(MAP.get_or_init(load), addr)
}

/// Names `addr` with the map if it is loaded already (see [`preload`]), else hex: never blocks.
pub fn name_ready(addr: usize) -> String {
    describe(MAP.get().map_or(&[][..], Vec::as_slice), addr)
}

fn describe(map: &[(usize, usize, String)], addr: usize) -> String {
    if let Some(n) = lookup(map, addr) {
        return n;
    }
    if EXE_TEXT.contains(&addr) || addr < EXE_TEXT.start {
        return format!("exe:{addr:#x}");
    }
    dso_name(addr)
}

#[cfg(target_os = "linux")]
fn dso_name(addr: usize) -> String {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(addr as *const libc::c_void, &mut info) } == 0 {
        return format!("{addr:#x}");
    }
    let lib = if info.dli_fname.is_null() {
        String::new()
    } else {
        let full = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy();
        full.rsplit('/').next().unwrap_or("").to_string()
    };
    if info.dli_sname.is_null() {
        return format!("{lib}+{:#x}", addr.saturating_sub(info.dli_fbase as usize));
    }
    format!("{lib}!{}", unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy())
}

#[cfg(not(target_os = "linux"))]
fn dso_name(addr: usize) -> String {
    format!("{addr:#x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_and_unmapped_functions_with_offsets() {
        let map = parse_map("a9a900 1500 APrimalDinoCharacter::HandleUnstasised\n26f5310 4c0 UWorld::DestroyActor\nbad line\n");
        assert_eq!(lookup(&map, 0xa9b29d).as_deref(), Some("APrimalDinoCharacter::HandleUnstasised+0x99d"));
        assert_eq!(lookup(&map, 0xa9a170 + 0x10).as_deref(), Some("APrimalDinoCharacter::Stasis+0x10"));
        assert_eq!(lookup(&map, 0x26f5310 + 0x4c0), None, "one past the end is outside");
        assert_eq!(describe(&map, 0x700000), "exe:0x700000");
    }
}
