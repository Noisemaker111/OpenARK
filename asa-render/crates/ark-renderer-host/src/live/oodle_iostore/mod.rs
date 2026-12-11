//! Dynamic `oo2core_9_win64.dll` (`OodleLZ_Decompress`) binding and lazy process-wide
//! UE 5.8.3 IoStore (`.utoc`/`.ucas`) bulk reader for `ark-renderer-host`.
//!
//! Wires Track 16's [`IoStoreBulkReader`] into `cache_mesh.rs` (Nanite `StreamablePages` leaf
//! clusters — closes `E001`) and `cache_tex.rs` (512–1024 px Virtual Texture chunks and
//! non-resident BC1/BC3/BC4/BC5/BC7 `UTexture2D` mips — closes `E003`), with fail-closed
//! fallback on non-Windows test hosts and optional HTTP Range fallback to the local virtual
//! streaming proxy (`asa-client-stream`, `GET /ucas/<stem>`) when a `.ucas` is streamed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use ark_ue_bridge::extract::{is_valid_user_range, MemoryReader};
use ark_ue_bridge::live_mesh::iostore_bulk::{
    format, read_nanite_streamable_bulk_descriptor, read_vt_chunk_bulk_descriptor, stitch_vt_mip_from_chunk_bytes,
    BulkDataDescriptor, IoChunkId, IoChunkType, IoStoreBulkError, IoStoreBulkReader, IoStoreCacheStats, UtocIndex,
    VtMipLayout,
};
use ark_ue_bridge::live_mesh::material_vt::{
    expected_mip_bytes, read_virtual_texture_info, resolve_pixel_format, PLATFORM_DATA_VT_DATA, VT_BASE_OFFSET_PER_MIP,
    VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_CHUNK_STRIDE,
    VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_INDEX_PER_CHUNK, VT_TILE_INDEX_PER_MIP, VT_TILE_OFFSET_ADDRESSES,
    VT_TILE_OFFSET_DATA, VT_TILE_OFFSET_DATA_STRIDE, VT_TILE_OFFSET_IN_CHUNK, VT_TILE_OFFSET_OFFSETS,
};
use ark_ue_bridge::live_mesh::nanite::{
    self, decode_static_mesh_nanite_budgeted, read_static_mesh_nanite_header, DecodedNaniteMesh,
};
use ark_ue_bridge::live_mesh::{PixelFormatKind, TextureMipData};

mod proxy;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
#[cfg(test)]
pub(crate) use proxy::decode_nanite_mesh_with_reader;
#[allow(unused_imports)]
pub(crate) use proxy::{
    decode_nanite_mesh_with_reader_budgeted, discover_paks_dir_from, iostore_stats, read_texture_mip_with_reader,
    try_decode_nanite_mesh_iostore_budgeted, try_read_texture_mip_iostore, VirtualStreamEndpoint, VirtualStreamProxy,
};

#[inline]
fn read_u16_le<R: MemoryReader>(reader: &R, addr: u64) -> Option<u16> {
    let mut buf = [0u8; 2];
    reader.read_bytes(addr, &mut buf).then(|| u16::from_le_bytes(buf))
}

#[inline]
fn read_u32_le<R: MemoryReader>(reader: &R, addr: u64) -> Option<u32> {
    let mut buf = [0u8; 4];
    reader.read_bytes(addr, &mut buf).then(|| u32::from_le_bytes(buf))
}

// Binary-verified UE 5.8.3 UTexture2D / FTexturePlatformData / FTexture2DMipMap offsets
// matching `ark_ue_bridge::live_mesh::material_vt` (`ArkAscended.exe` 98.15, TS=0x8B49AECB).
const TEX2D_PLATFORM_DATA: u64 = 0x160;
const PLATFORM_DATA_PIXEL_FORMAT: u64 = 0x0C;
const PLATFORM_DATA_MIPS: u64 = 0x18;
const MIP_BULK_DATA: u64 = 0x20;
const MIP_SIZE_X: u64 = 0x48;
const MIP_SIZE_Y: u64 = 0x4A;

const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
const DEFAULT_STEAM_PAKS_DIR: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks";
const VIRTUAL_PROXY_TIMEOUT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// 1. Dynamic OodleLZ_Decompress Binding (oo2core_9_win64.dll)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod oodle_win32 {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::OnceLock;

    const OODLELZ_FUZZ_SAFE_YES: i32 = 1;
    const OODLELZ_CHECK_CRC_NO: i32 = 0;
    const OODLELZ_VERBOSITY_NONE: i32 = 0;
    /// `OodleLZ_Decode_Unthreaded == OodleLZ_Decode_ThreadPhaseAll == 3` in Oodle 2.x.
    const OODLELZ_DECODE_UNTHREADED: i32 = 3;

    type OodleLzDecompressFn = unsafe extern "system" fn(
        comp_buf: *const u8,
        comp_buf_size: isize,
        raw_buf: *mut u8,
        raw_len: isize,
        fuzz_safe: i32,
        check_crc: i32,
        verbosity: i32,
        dec_buf_base: *mut c_void,
        dec_buf_size: isize,
        fp_callback: *mut c_void,
        callback_user_data: *mut c_void,
        decoder_memory: *mut c_void,
        decoder_memory_size: isize,
        thread_phase: i32,
    ) -> isize;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    }

    static OODLE_FN: OnceLock<Option<OodleLzDecompressFn>> = OnceLock::new();

    fn to_wide_nul(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn lookup_symbol(hmod: *mut c_void) -> Option<OodleLzDecompressFn> {
        if hmod.is_null() {
            return None;
        }
        // SAFETY: `hmod` is a valid HMODULE from GetModuleHandleW / LoadLibraryW and the symbol
        // name is NUL-terminated ASCII.
        let proc = unsafe { GetProcAddress(hmod, b"OodleLZ_Decompress\0".as_ptr()) };
        if proc.is_null() {
            return None;
        }
        // SAFETY: `OodleLZ_Decompress` in `oo2core_*_win64.dll` uses the x64 Windows C/system ABI.
        Some(unsafe { std::mem::transmute::<*mut c_void, OodleLzDecompressFn>(proc) })
    }

    fn resolve_oodle_fn() -> Option<OodleLzDecompressFn> {
        // 1. Check already-loaded modules in the host process (zero disk I/O).
        for mod_name in ["oo2core_9_win64.dll", "oo2core_8_win64.dll", "oo2core_7_win64.dll"] {
            let wide = to_wide_nul(std::ffi::OsStr::new(mod_name));
            // SAFETY: NUL-terminated UTF-16 module name.
            let hmod = unsafe { GetModuleHandleW(wide.as_ptr()) };
            if let Some(f) = lookup_symbol(hmod) {
                return Some(f);
            }
        }
        // Also check the host executable itself in case Oodle is re-exported or statically linked
        // (`ArkAscended.exe` 98.15, TS=0x8B49AECB, SizeOfImage=0x0EE81000: `oo2::OodleLZ_Decompress`
        // at RVA 0x09EC8440, verified fail-closed via PE timestamp + SizeOfImage + 15B prologue).
        // SAFETY: NULL requests the current process executable module handle.
        let exe_mod = unsafe { GetModuleHandleW(std::ptr::null()) };
        if let Some(f) = lookup_symbol(exe_mod) {
            return Some(f);
        }
        if let Some(f) = lookup_static_ark_oodle(exe_mod) {
            return Some(f);
        }

        // 2. Search explicit env override, ArkAscended.exe dir, and Engine/Binaries/ThirdParty/Oodle/.
        let exe_dir = super::proxy::current_exe_dir();
        let paks_dir = super::proxy::discover_paks_dir();
        let env_dll = std::env::var_os("ASA_OODLE_DLL").map(std::path::PathBuf::from);
        for candidate in super::oodle_dll_search_candidates(exe_dir.as_deref(), paks_dir.as_deref(), env_dll.as_deref())
        {
            if !candidate.is_file() {
                continue;
            }
            if let Some(f) = try_load_dll(&candidate) {
                return Some(f);
            }
        }

        // 3. Final system / PATH lookup for oo2core_9_win64.dll.
        for dll in ["oo2core_9_win64.dll", "oo2core_8_win64.dll"] {
            let wide = to_wide_nul(std::ffi::OsStr::new(dll));
            // SAFETY: NUL-terminated UTF-16 DLL name.
            let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
            if let Some(f) = lookup_symbol(hmod) {
                return Some(f);
            }
        }
        None
    }

    const ARK_98_15_TIMESTAMP: u32 = 0x8B49_AECB;
    const ARK_98_15_SIZE_OF_IMAGE: u32 = 0x0EE8_1000;
    const ARK_98_15_OODLE_DECOMPRESS_RVA: usize = 0x09EC_8440;
    const ARK_98_15_OODLE_PROLOGUE: [u8; 15] = [
        0x3E, 0x3E, 0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
    ];

    fn lookup_static_ark_oodle(hmod: *mut c_void) -> Option<OodleLzDecompressFn> {
        if hmod.is_null() {
            return None;
        }
        let base = hmod as *const u8;
        // SAFETY: `hmod` is the current process main executable image base (`GetModuleHandleW(NULL)`),
        // mapped for at least its PE header (1 page) and, once verified, `ARK_98_15_SIZE_OF_IMAGE`.
        unsafe {
            if *base != b'M' || *base.add(1) != b'Z' {
                return None;
            }
            let e_lfanew = u32::from_le_bytes(std::slice::from_raw_parts(base.add(0x3C), 4).try_into().ok()?) as usize;
            if e_lfanew > 0x1000 {
                return None;
            }
            let pe = base.add(e_lfanew);
            if std::slice::from_raw_parts(pe, 4) != b"PE\0\0" {
                return None;
            }
            let timestamp = u32::from_le_bytes(std::slice::from_raw_parts(pe.add(8), 4).try_into().ok()?);
            let size_of_image = u32::from_le_bytes(std::slice::from_raw_parts(pe.add(24 + 56), 4).try_into().ok()?);
            if timestamp != ARK_98_15_TIMESTAMP || size_of_image != ARK_98_15_SIZE_OF_IMAGE {
                return None;
            }
            let fn_ptr = base.add(ARK_98_15_OODLE_DECOMPRESS_RVA);
            if std::slice::from_raw_parts(fn_ptr, ARK_98_15_OODLE_PROLOGUE.len()) != ARK_98_15_OODLE_PROLOGUE {
                return None;
            }
            Some(std::mem::transmute::<*const u8, OodleLzDecompressFn>(fn_ptr))
        }
    }

    fn try_load_dll(path: &Path) -> Option<OodleLzDecompressFn> {
        let wide = to_wide_nul(path.as_os_str());
        // SAFETY: NUL-terminated UTF-16 path to an existing DLL file.
        let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
        lookup_symbol(hmod)
    }

    pub(super) fn is_available() -> bool {
        OODLE_FN.get_or_init(resolve_oodle_fn).is_some()
    }

    pub(super) fn decompress(compressed: &[u8], expected_uncomp: usize) -> Result<Vec<u8>, String> {
        let Some(func) = *OODLE_FN.get_or_init(resolve_oodle_fn) else {
            return Err("oo2core_9_win64.dll (OodleLZ_Decompress) not found".to_string());
        };
        let comp_len = isize::try_from(compressed.len()).map_err(|_| "compressed block exceeds isize".to_string())?;
        let raw_len =
            isize::try_from(expected_uncomp).map_err(|_| "expected uncompressed length exceeds isize".to_string())?;
        let mut out = vec![0u8; expected_uncomp];
        // SAFETY: `compressed` and `out` are valid buffers of lengths `comp_len` and `raw_len`.
        // `OODLELZ_FUZZ_SAFE_YES` (1) bounds all reads/writes inside the provided buffers.
        let decoded = unsafe {
            func(
                compressed.as_ptr(),
                comp_len,
                out.as_mut_ptr(),
                raw_len,
                OODLELZ_FUZZ_SAFE_YES,
                OODLELZ_CHECK_CRC_NO,
                OODLELZ_VERBOSITY_NONE,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                OODLELZ_DECODE_UNTHREADED,
            )
        };
        if decoded != raw_len {
            return Err(format!("OodleLZ_Decompress returned {decoded}, expected {raw_len}"));
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
mod oodle_win32 {
    pub(super) fn is_available() -> bool {
        false
    }

    pub(super) fn decompress(_compressed: &[u8], _expected_uncomp: usize) -> Result<Vec<u8>, String> {
        Err("OodleLZ_Decompress unavailable on non-Windows host".to_string())
    }
}

/// Builds the ordered list of candidate `oo2core_*_win64.dll` paths from the game exe directory,
/// `ShooterGame/Content/Paks` directory, and optional `ASA_OODLE_DLL` override.
#[allow(dead_code)]
pub(crate) fn oodle_dll_search_candidates(
    exe_dir: Option<&Path>,
    paks_dir: Option<&Path>,
    env_override: Option<&Path>,
) -> Vec<PathBuf> {
    const DLL_NAMES: [&str; 2] = ["oo2core_9_win64.dll", "oo2core_8_win64.dll"];
    let mut out = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    if let Some(p) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        push_unique(p.to_path_buf());
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        for dll in DLL_NAMES {
            push_unique(dir.join(dll));
        }
        let mut cur = Some(dir);
        for _ in 0..4 {
            if let Some(d) = cur {
                roots.push(d.to_path_buf());
                cur = d.parent();
            }
        }
    }
    if let Some(dir) = paks_dir {
        let mut cur = Some(dir);
        for _ in 0..4 {
            if let Some(d) = cur {
                if !roots.iter().any(|r| r == d) {
                    roots.push(d.to_path_buf());
                }
                cur = d.parent();
            }
        }
    }

    for root in &roots {
        for rel in [
            "Engine/Binaries/ThirdParty/Oodle/Win64",
            "Engine/Binaries/ThirdParty/Oodle",
            "Engine/Binaries/Win64",
            "ShooterGame/Binaries/Win64",
        ] {
            for dll in DLL_NAMES {
                push_unique(root.join(rel).join(dll));
            }
        }
    }
    out
}

/// Returns `true` if `OodleLZ_Decompress` was successfully bound on this host.
#[allow(dead_code)]
pub(crate) fn oodle_decompress_available() -> bool {
    oodle_win32::is_available()
}

/// Pluggable [`ark_ue_bridge::live_mesh::iostore_bulk::BlockDecompressor`] callback supporting
/// uncompressed (`"None"`) and Oodle Kraken/Mermaid/Selkie (`"Oodle"`) blocks.
pub(crate) fn decompress_iostore_block(
    method: &str,
    compressed: &[u8],
    expected_uncomp: usize,
) -> Result<Vec<u8>, String> {
    if expected_uncomp == 0 || expected_uncomp > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
        return Err(format!("invalid expected uncompressed block size {expected_uncomp}"));
    }
    let norm = method.trim_matches('\0').trim();
    if norm.is_empty() || norm.eq_ignore_ascii_case("none") {
        if compressed.len() != expected_uncomp {
            return Err(format!(
                "raw block len {} != expected {}",
                compressed.len(),
                expected_uncomp
            ));
        }
        return Ok(compressed.to_vec());
    }
    if norm.len() >= 5 && norm[..5].eq_ignore_ascii_case("oodle") {
        if compressed.is_empty() {
            return Err("empty compressed Oodle block".to_string());
        }
        return oodle_win32::decompress(compressed, expected_uncomp);
    }
    Err(format!("unsupported IoStore compression method: {norm:?}"))
}
