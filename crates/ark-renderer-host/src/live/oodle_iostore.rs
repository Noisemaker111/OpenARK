//! Dynamic `oo2core_9_win64.dll` (`OodleLZ_Decompress`) binding and lazy process-wide
//! UE 5.8.3 IoStore (`.utoc`/`.ucas`) bulk reader for `ark-renderer-host`.
//!
//! Wires Track 16's [`IoStoreBulkReader`] into `cache_mesh.rs` (Nanite `StreamablePages` leaf
//! clusters — closes `E001`) and `cache_tex.rs` (512–1024 px Virtual Texture chunks and
//! non-resident BC1/BC3/BC4/BC5/BC7 `UTexture2D` mips — closes `E003`), with fail-closed
//! fallback on non-Windows test hosts and optional HTTP Range fallback to the local virtual
//! streaming proxy (`asa-client-stream`, `GET /ucas/<stem>`) when a `.ucas` is streamed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use ark_ue_bridge::extract::{is_valid_user_range, MemoryReader};
use ark_ue_bridge::live_mesh::iostore_bulk::{
    format, read_nanite_streamable_bulk_descriptor, read_vt_chunk_bulk_descriptor,
    stitch_vt_mip_from_chunk_bytes, BulkDataDescriptor, IoChunkId, IoChunkType, IoStoreBulkError,
    IoStoreBulkReader, IoStoreCacheStats, UtocIndex, VtMipLayout,
};
use ark_ue_bridge::live_mesh::material_vt::{
    expected_mip_bytes, read_virtual_texture_info, resolve_pixel_format, PLATFORM_DATA_VT_DATA,
    VT_BASE_OFFSET_PER_MIP, VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP,
    VT_CHUNK_SIZE_IN_BYTES, VT_CHUNK_STRIDE, VT_TILE_DATA_OFFSET_PER_LAYER,
    VT_TILE_INDEX_PER_CHUNK, VT_TILE_INDEX_PER_MIP, VT_TILE_OFFSET_ADDRESSES, VT_TILE_OFFSET_DATA,
    VT_TILE_OFFSET_DATA_STRIDE, VT_TILE_OFFSET_IN_CHUNK, VT_TILE_OFFSET_OFFSETS,
};
use ark_ue_bridge::live_mesh::nanite::{
    self, decode_nanite_page, merge_clusters_to_mesh, read_nanite_page_streaming_states,
    read_nanite_root_page_bytes, read_nanite_streamable_page_bytes,
    read_static_mesh_nanite_header, read_streaming_manager_staged_pages, DecodedNaniteCluster,
    DecodedNaniteMesh,
};
use ark_ue_bridge::live_mesh::{PixelFormatKind, TextureMipData};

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
        let exe_dir = super::current_exe_dir();
        let paks_dir = super::discover_paks_dir();
        let env_dll = std::env::var_os("ASA_OODLE_DLL").map(std::path::PathBuf::from);
        for candidate in super::oodle_dll_search_candidates(
            exe_dir.as_deref(),
            paks_dir.as_deref(),
            env_dll.as_deref(),
        ) {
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
        let comp_len = isize::try_from(compressed.len())
            .map_err(|_| "compressed block exceeds isize".to_string())?;
        let raw_len = isize::try_from(expected_uncomp)
            .map_err(|_| "expected uncompressed length exceeds isize".to_string())?;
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
            return Err(format!(
                "OodleLZ_Decompress returned {decoded}, expected {raw_len}"
            ));
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
mod oodle_win32 {
    pub(super) fn is_available() -> bool {
        false
    }

    pub(super) fn decompress(
        _compressed: &[u8],
        _expected_uncomp: usize,
    ) -> Result<Vec<u8>, String> {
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
        return Err(format!(
            "invalid expected uncompressed block size {expected_uncomp}"
        ));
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

// ---------------------------------------------------------------------------
// 2. Auto-Discovery of ShooterGame/Content/Paks & Virtual Streaming Proxy
// ---------------------------------------------------------------------------

fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Reads `"paks_dir"` and `"listen_addr"` from a sibling `ark-stream.json` when present.
fn read_stream_config_hints(exe_dir: &Path) -> (Option<PathBuf>, Option<String>) {
    let cfg_path = exe_dir.join(STREAM_CONFIG_FILENAME);
    let Ok(text) = std::fs::read_to_string(&cfg_path) else {
        return (None, None);
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (None, None);
    };
    let paks_dir = val
        .get("paks_dir")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let listen_addr = val
        .get("listen_addr")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    (paks_dir, listen_addr)
}

/// Pure, testable `ShooterGame/Content/Paks` discovery respecting `ASA_PAKS_DIR`, sibling
/// `ark-stream.json`, relative layout from `ArkAscended.exe`, and (on Windows) default Steam path.
pub(crate) fn discover_paks_dir_from(
    exe_dir: Option<&Path>,
    env_override: Option<&Path>,
    allow_default_steam: bool,
) -> Option<PathBuf> {
    if let Some(dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
    }

    if let Some(dir) = exe_dir {
        let (cfg_paks, _) = read_stream_config_hints(dir);
        if let Some(p) = cfg_paks.filter(|p| p.is_dir()) {
            return Some(p);
        }
        for rel in [
            "../../Content/Paks",
            "../../../ShooterGame/Content/Paks",
            "ShooterGame/Content/Paks",
            "Content/Paks",
        ] {
            let candidate = dir.join(rel);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }

    if allow_default_steam && cfg!(windows) {
        let steam = PathBuf::from(DEFAULT_STEAM_PAKS_DIR);
        if steam.is_dir() {
            return Some(steam);
        }
    }
    None
}

fn discover_paks_dir() -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    let env_dir = std::env::var_os("ASA_PAKS_DIR").map(PathBuf::from);
    discover_paks_dir_from(exe_dir.as_deref(), env_dir.as_deref(), env_dir.is_none())
}

/// Parsed HTTP endpoint for `asa-client-stream` (`GET /ucas/<stem>` with `Range: bytes=s-e`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualStreamEndpoint {
    pub(crate) addr: SocketAddr,
    pub(crate) host_header: String,
    pub(crate) base_path: String,
}

impl VirtualStreamEndpoint {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let rest = trimmed.strip_prefix("http://").unwrap_or(trimmed);
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let addr: SocketAddr = authority.parse().ok()?;
        let base_path = path.trim_end_matches('/').to_string();
        Some(Self {
            addr,
            host_header: authority.to_string(),
            base_path,
        })
    }

    fn request_path_for_stem(&self, stem: &str) -> String {
        if self.base_path.is_empty() {
            format!("/ucas/{stem}")
        } else if self.base_path.ends_with("/ucas") {
            format!("{}/{stem}", self.base_path)
        } else {
            self.base_path.clone()
        }
    }
}

struct VirtualUtocContainer {
    stem: String,
    index: UtocIndex,
}

/// Fallback reader for streamed `.utoc` containers whose `.ucas` is not present on disk
/// (e.g., thin-client `pakchunk99-Windows.utoc` backed by `asa-client-stream` on `127.0.0.1:18791`).
pub(crate) struct VirtualStreamProxy {
    endpoint: VirtualStreamEndpoint,
    containers: Vec<VirtualUtocContainer>,
}

impl VirtualStreamProxy {
    pub(crate) fn new(endpoint: VirtualStreamEndpoint) -> Self {
        Self {
            endpoint,
            containers: Vec::new(),
        }
    }

    pub(crate) fn mount_utoc_bytes(
        &mut self,
        stem: impl Into<String>,
        utoc_bytes: &[u8],
    ) -> Result<usize, IoStoreBulkError> {
        let index = UtocIndex::parse(utoc_bytes)?;
        let count = index.chunk_ids.len();
        self.containers.push(VirtualUtocContainer {
            stem: stem.into(),
            index,
        });
        Ok(count)
    }

    fn contains_chunk(&self, id: &IoChunkId) -> bool {
        self.locate_chunk(id).is_some()
    }

    fn locate_chunk(&self, id: &IoChunkId) -> Option<(usize, usize)> {
        if !id.is_valid() {
            return None;
        }
        for (ci, c) in self.containers.iter().enumerate().rev() {
            if let Some(idx) = c.index.lookup_chunk_index(id) {
                return Some((ci, idx));
            }
        }
        None
    }

    fn fetch_ucas_range(
        &self,
        stem: &str,
        start: u64,
        len: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let end = start
            .checked_add((len - 1) as u64)
            .ok_or_else(|| IoStoreBulkError::Io("virtual proxy range overflow".to_string()))?;
        let mut stream = TcpStream::connect_timeout(&self.endpoint.addr, VIRTUAL_PROXY_TIMEOUT)
            .map_err(|e| {
                IoStoreBulkError::Io(format!("virtual proxy connect {}: {e}", self.endpoint.addr))
            })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(VIRTUAL_PROXY_TIMEOUT));
        let _ = stream.set_write_timeout(Some(VIRTUAL_PROXY_TIMEOUT));

        let req_path = self.endpoint.request_path_for_stem(stem);
        let req = format!(
            "GET {req_path} HTTP/1.1\r\nHost: {}\r\nRange: bytes={start}-{end}\r\nConnection: close\r\n\r\n",
            self.endpoint.host_header
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy write: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy status read: {e}")))?;
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if status_code != 206 && status_code != 200 {
            return Err(IoStoreBulkError::Io(format!(
                "virtual proxy HTTP {status_code} for {req_path} [{start}-{end}]"
            )));
        }
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy header read: {e}")))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut body = vec![0u8; len];
        reader
            .read_exact(&mut body)
            .map_err(|e| IoStoreBulkError::Io(format!("virtual proxy body read ({len} B): {e}")))?;
        Ok(body)
    }

    /// Reads an exact uncompressed byte slice from a streamed `.ucas` container via HTTP Range.
    pub(crate) fn read_chunk_slice(
        &self,
        chunk_id: IoChunkId,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if !chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        if length > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: length,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        if length == 0 {
            return Ok(Vec::new());
        }
        let (ci, entry_idx) = self
            .locate_chunk(&chunk_id)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;
        let container = &self.containers[ci];
        let ol = *container
            .index
            .offset_lengths
            .get(entry_idx)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;
        let slice_end = offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        if slice_end > ol.length {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            });
        }

        let block_size = u64::from(container.index.header.compression_block_size);
        let abs_start = ol
            .offset
            .checked_add(offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let abs_end = abs_start
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let first_block = usize::try_from(abs_start / block_size).map_err(|_| {
            IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            }
        })?;
        let last_block = usize::try_from((abs_end - 1) / block_size).map_err(|_| {
            IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            }
        })?;

        let mut out = Vec::with_capacity(length);
        let mut offset_in_block = (abs_start % block_size) as usize;
        let mut remaining = length;

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = container
                .index
                .compression_blocks
                .get(bi)
                .ok_or(IoStoreBulkError::BlockOutOfBounds {
                    block_index: bi,
                    block_count: container.index.compression_blocks.len(),
                })?;
            let expected_uncomp = blk.uncompressed_size as usize;
            if expected_uncomp == 0 || expected_uncomp > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: expected_uncomp,
                    actual: 0,
                });
            }
            let raw = self.fetch_ucas_range(&container.stem, blk.offset, blk.compressed_size as usize)?;
            let method = container.index.method_name(blk.compression_method_index)?;
            let decoded = decompress_iostore_block(method, &raw, expected_uncomp).map_err(
                |detail| IoStoreBulkError::DecompressionFailed {
                    method: method.to_string(),
                    detail,
                },
            )?;
            if offset_in_block >= decoded.len() {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: offset_in_block + 1,
                    actual: decoded.len(),
                });
            }
            let take = remaining.min(decoded.len() - offset_in_block);
            out.extend_from_slice(&decoded[offset_in_block..offset_in_block + take]);
            remaining -= take;
            offset_in_block = 0;
        }
        Ok(out)
    }

    pub(crate) fn read_bulk_descriptor_slice(
        &self,
        desc: &BulkDataDescriptor,
        relative_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if desc.is_unused() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "BULKDATA_Unused flag is set",
            ));
        }
        if !desc.chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        let base_offset = desc.bulk_offset.ok_or(IoStoreBulkError::InvalidBulkDescriptor(
            "BulkDataOffset is INDEX_NONE",
        ))?;
        let rel_end = relative_offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;
        if rel_end > desc.bulk_size {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            });
        }
        let chunk_offset =
            base_offset
                .checked_add(relative_offset)
                .ok_or(IoStoreBulkError::SliceOutOfBounds {
                    offset: relative_offset,
                    length,
                    chunk_length: desc.bulk_size,
                })?;

        let resolved_id = if self.contains_chunk(&desc.chunk_id) {
            desc.chunk_id
        } else if desc.is_optional_payload() {
            let opt_id = desc.chunk_id.with_chunk_type(IoChunkType::OptionalBulkData);
            if self.contains_chunk(&opt_id) {
                opt_id
            } else {
                return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
            }
        } else {
            return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
        };
        self.read_chunk_slice(resolved_id, chunk_offset, length)
    }
}

fn discover_virtual_proxy_endpoint() -> Option<VirtualStreamEndpoint> {
    if let Ok(url) = std::env::var("ASA_VIRTUAL_UCAS_URL") {
        if let Some(ep) = VirtualStreamEndpoint::parse(&url) {
            return Some(ep);
        }
    }
    if let Some(exe_dir) = current_exe_dir() {
        let (_, listen_addr) = read_stream_config_hints(&exe_dir);
        if let Some(addr) = listen_addr {
            if let Some(ep) = VirtualStreamEndpoint::parse(&addr) {
                return Some(ep);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 3. Lazy Process-Wide IoStoreBulkReader Singleton (OnceLock<Mutex<...>>)
// ---------------------------------------------------------------------------

static GLOBAL_IOSTORE: OnceLock<Mutex<IoStoreBulkReader>> = OnceLock::new();
static GLOBAL_VIRTUAL_PROXY: OnceLock<Option<VirtualStreamProxy>> = OnceLock::new();

fn mount_paks_into_readers(paks_dir: &Path) -> (IoStoreBulkReader, Option<VirtualStreamProxy>) {
    let mut reader = IoStoreBulkReader::with_decompressor(
        format::DEFAULT_CACHE_CAPACITY_BYTES,
        Box::new(decompress_iostore_block),
    );
    let mut proxy = discover_virtual_proxy_endpoint().map(VirtualStreamProxy::new);

    let Ok(entries) = std::fs::read_dir(paks_dir) else {
        return (reader, None);
    };
    let mut utocs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("utoc"))
        {
            utocs.push(path);
        }
    }
    utocs.sort();

    for utoc in utocs {
        let Some(stem) = utoc.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let ucas_path = paks_dir.join(format!("{stem}.ucas"));
        if ucas_path.is_file() {
            let _ = reader.mount_utoc_file(&utoc);
        } else if let Some(ref mut vp) = proxy {
            if let Ok(bytes) = std::fs::read(&utoc) {
                let _ = vp.mount_utoc_bytes(stem, &bytes);
            }
        }
    }

    let proxy = proxy.filter(|vp| !vp.containers.is_empty());
    (reader, proxy)
}

fn ensure_global_initialized() {
    if GLOBAL_IOSTORE.get().is_some() {
        return;
    }
    let (reader, proxy) = if let Some(paks_dir) = discover_paks_dir() {
        mount_paks_into_readers(&paks_dir)
    } else {
        (
            IoStoreBulkReader::with_decompressor(
                format::DEFAULT_CACHE_CAPACITY_BYTES,
                Box::new(decompress_iostore_block),
            ),
            None,
        )
    };
    let _ = GLOBAL_VIRTUAL_PROXY.set(proxy);
    let _ = GLOBAL_IOSTORE.set(Mutex::new(reader));
}

fn global_iostore() -> &'static Mutex<IoStoreBulkReader> {
    ensure_global_initialized();
    GLOBAL_IOSTORE.get().expect("GLOBAL_IOSTORE initialized")
}

fn global_virtual_proxy() -> Option<&'static VirtualStreamProxy> {
    ensure_global_initialized();
    GLOBAL_VIRTUAL_PROXY.get().and_then(Option::as_ref)
}

/// Returns a snapshot of the global IoStore bounded LRU cache telemetry.
#[allow(dead_code)]
pub(crate) fn iostore_stats() -> IoStoreCacheStats {
    global_iostore()
        .lock()
        .map(|g| g.stats())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 4. Nanite Leaf-Cluster Decode Helper (Closes E001)
// ---------------------------------------------------------------------------

/// Decodes a `UStaticMesh`'s Nanite clusters via an explicit [`IoStoreBulkReader`] (and optional
/// [`VirtualStreamProxy`] fallback for streamed `.ucas` containers).
pub(crate) fn decode_nanite_mesh_with_reader<R: MemoryReader>(
    iostore: &mut IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    let local = iostore
        .decode_static_mesh_nanite_with_iostore(reader, exe_base, static_mesh_ptr, target_lod_error)
        .ok();
    if let Some(ref mesh) = local {
        if mesh.streamable_pages_decoded > 0 || virtual_proxy.is_none() {
            return local;
        }
    }
    if let Some(proxy) = virtual_proxy {
        if let Some(proxy_mesh) =
            decode_nanite_mesh_via_proxy(proxy, reader, exe_base, static_mesh_ptr, target_lod_error)
        {
            let better = local.as_ref().is_none_or(|l| {
                proxy_mesh.streamable_pages_decoded > l.streamable_pages_decoded
                    || proxy_mesh.indices.len() > l.indices.len()
            });
            if better {
                return Some(proxy_mesh);
            }
        }
    }
    local
}

/// Process-wide Nanite IoStore fallback entry point used by `cache_mesh.rs`.
pub(crate) fn try_decode_nanite_mesh_iostore<R: MemoryReader>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    let mut guard = global_iostore().lock().ok()?;
    let proxy = global_virtual_proxy();
    if guard.container_count() == 0 && proxy.is_none() {
        return None;
    }
    decode_nanite_mesh_with_reader(
        &mut guard,
        proxy,
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
    )
}

fn decode_nanite_mesh_via_proxy<R: MemoryReader>(
    proxy: &VirtualStreamProxy,
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)
        .filter(|m| m.has_nanite_data())?;
    let states = read_nanite_page_streaming_states(reader, &meta).filter(|s| !s.is_empty())?;
    let streamable_desc = read_nanite_streamable_bulk_descriptor(reader, meta.resources_ptr)?;
    if !streamable_desc.has_iostore_location() {
        return None;
    }

    let root_count = meta.num_root_pages.min(states.len() as u32);
    let mut staged_pages = if exe_base != 0
        && meta.is_registered_in_streaming_manager()
        && (states.len() as u32) > root_count
    {
        read_streaming_manager_staged_pages(reader, exe_base, &meta, &states)
    } else {
        BTreeMap::new()
    };

    let mut streaming_clusters: Vec<DecodedNaniteCluster> = Vec::new();
    let mut streaming_groups: BTreeSet<u32> = BTreeSet::new();
    let mut streamable_pages_decoded = 0usize;
    let total_streaming_pages = (states.len() as u32).saturating_sub(root_count) as usize;

    for page_idx in root_count..(states.len() as u32) {
        let state = &states[page_idx as usize];
        let bulk_size = state.bulk_size as usize;
        if bulk_size == 0 || bulk_size > nanite::offsets::MAX_SAFE_PAGE_BYTES {
            continue;
        }
        let page_bytes = read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
            .or_else(|| staged_pages.remove(&page_idx))
            .or_else(|| {
                proxy
                    .read_bulk_descriptor_slice(
                        &streamable_desc,
                        u64::from(state.bulk_offset),
                        bulk_size,
                    )
                    .ok()
            });
        let Some(bytes) = page_bytes else {
            continue;
        };
        if let Ok(decoded) = decode_nanite_page(
            &bytes,
            meta.position_precision,
            meta.normal_precision,
            target_lod_error,
        ) {
            if !decoded.is_empty() {
                for c in &decoded {
                    streaming_groups.insert(c.group_index);
                }
                streaming_clusters.extend(decoded);
                streamable_pages_decoded += 1;
            }
        }
    }

    let mut root_clusters: Vec<DecodedNaniteCluster> = Vec::new();
    let mut root_pages_decoded = 0usize;
    if meta.has_resident_root_data() {
        for root_idx in 0..root_count {
            let Some(bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx) else {
                continue;
            };
            if let Ok(decoded) = decode_nanite_page(
                &bytes,
                meta.position_precision,
                meta.normal_precision,
                target_lod_error,
            ) {
                if !decoded.is_empty() {
                    root_clusters.extend(decoded);
                    root_pages_decoded += 1;
                }
            }
        }
    }

    let source_cluster_count = streaming_clusters.len() + root_clusters.len();
    if source_cluster_count == 0 {
        return None;
    }
    let selected: Vec<DecodedNaniteCluster> = if streamable_pages_decoded > 0 {
        let all_streaming_loaded =
            total_streaming_pages > 0 && streamable_pages_decoded == total_streaming_pages;
        let mut combined = Vec::with_capacity(source_cluster_count);
        combined.extend(streaming_clusters);
        if target_lod_error <= 0.0 {
            for c in root_clusters {
                let is_full_leaf = (c.flags & nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0;
                let superseded = streaming_groups.contains(&c.group_index);
                if is_full_leaf || (!all_streaming_loaded && !superseded) {
                    combined.push(c);
                }
            }
        }
        combined
    } else {
        root_clusters
    };

    let selected_cluster_count = selected.len();
    let mut mesh = merge_clusters_to_mesh(&selected);
    mesh.source_cluster_count = source_cluster_count;
    mesh.selected_cluster_count = selected_cluster_count;
    mesh.root_pages_decoded = root_pages_decoded;
    mesh.streamable_pages_decoded = streamable_pages_decoded;
    (!mesh.positions.is_empty() && !mesh.indices.is_empty()).then_some(mesh)
}

// ---------------------------------------------------------------------------
// 5. Texture Mip (VT + Non-VT BC1/BC3/BC4/BC5/BC7) IoStore Helper (Closes E003)
// ---------------------------------------------------------------------------

fn read_u32_tarray_local<R: MemoryReader>(
    reader: &R,
    addr: u64,
    max_elems: usize,
) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

fn read_vt_mip_via_proxy<R: MemoryReader>(
    proxy: &VirtualStreamProxy,
    reader: &R,
    exe_base: u64,
    vt_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<TextureMipData> {
    let info = read_virtual_texture_info(reader, exe_base, vt_ptr)?;
    if layer_index >= info.num_layers || layer_index >= 8 {
        return None;
    }
    let chunks_hdr = reader
        .read_tarray_header(vt_ptr + VT_CHUNKS)
        .filter(|h| (1..=64).contains(&h.num))?;
    let chunk_index_per_mip = read_u32_tarray_local(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk =
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18)
            .unwrap_or_default();
    let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)?
    } else {
        Vec::new()
    };
    let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray_local(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)?
    } else {
        Vec::new()
    };
    let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
        reader.read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)?
    } else {
        Default::default()
    };

    for v_level in 0..info.num_mips {
        let mip_w = (info.block_width >> v_level).max(1);
        let mip_h = (info.block_height >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
            continue;
        };
        if chunk_idx >= chunks_hdr.num {
            continue;
        }
        let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
        if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
            continue;
        }
        let Some(chunk_size_in_bytes) = read_u32_le(reader, chunk_addr + VT_CHUNK_SIZE_IN_BYTES)
        else {
            continue;
        };
        let codec = reader
            .read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE + u64::from(layer_index))
            .unwrap_or(format::VT_CODEC_RAW_GPU);
        if codec != format::VT_CODEC_RAW_GPU {
            continue;
        }
        let Some(desc) = read_vt_chunk_bulk_descriptor(reader, chunk_addr) else {
            continue;
        };
        let read_len = usize::try_from(desc.bulk_size)
            .ok()
            .filter(|&n| n > 0 && n <= format::MAX_SAFE_BULK_SLICE_BYTES)
            .or_else(|| {
                (chunk_size_in_bytes > 0
                    && (chunk_size_in_bytes as usize) <= format::MAX_SAFE_BULK_SLICE_BYTES)
                    .then_some(chunk_size_in_bytes as usize)
            });
        let Some(read_len) = read_len else {
            continue;
        };
        let Ok(chunk_bytes) = proxy.read_bulk_descriptor_slice(&desc, 0, read_len) else {
            continue;
        };
        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray_local(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16)
            else {
                continue;
            };
            let Some(offs) = read_u32_tarray_local(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16)
            else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };
        let layout = VtMipLayout {
            info,
            v_level,
            layer_index,
            chunk_size_in_bytes,
            tile_offset_in_chunk: &tile_offset_in_chunk,
            tile_index_per_mip: &tile_index_per_mip,
            tile_index_per_chunk: &tile_index_per_chunk,
            chunk_index_per_mip: &chunk_index_per_mip,
            base_offset_per_mip: &base_offset_per_mip,
            tile_data_offset_per_layer: &tile_data_offset_per_layer,
            v2_addresses: &v2_addresses,
            v2_offsets: &v2_offsets,
        };
        if let Ok((mip, decoded, _)) = stitch_vt_mip_from_chunk_bytes(&layout, &chunk_bytes) {
            if decoded > 0 {
                return Some(mip);
            }
        }
    }
    None
}

fn read_non_vt_mip_with_iostore<R: MemoryReader>(
    iostore: &mut IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    platform: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let is_bc = matches!(
        format,
        PixelFormatKind::Bc1
            | PixelFormatKind::Bc2
            | PixelFormatKind::Bc3
            | PixelFormatKind::Bc4
            | PixelFormatKind::Bc5
            | PixelFormatKind::Bc7
    );

    let mut fallback: Option<(u32, u32, BulkDataDescriptor, usize)> = None;
    for i in 0..mips.num {
        let Some(mip_ptr) = reader
            .read_u64(mips.data + u64::from(i) * 8)
            .filter(|&p| is_valid_user_range(p, 0x50))
        else {
            continue;
        };
        let width = u32::from(read_u16_le(reader, mip_ptr + MIP_SIZE_X)?);
        let height = u32::from(read_u16_le(reader, mip_ptr + MIP_SIZE_Y)?);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            continue;
        }
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let expected = expected_mip_bytes(width, height, format);
        if expected == 0 || expected > format::MAX_SAFE_BULK_SLICE_BYTES {
            continue;
        }
        let Some(desc) = BulkDataDescriptor::read_from_memory(reader, mip_ptr + MIP_BULK_DATA)
        else {
            continue;
        };
        if !desc.has_iostore_location() || (desc.bulk_size as usize) < expected {
            continue;
        }

        if width <= max_dim && height <= max_dim {
            if let Ok(bytes) = iostore
                .read_bulk_descriptor_slice(&desc, 0, expected)
                .or_else(|e| match virtual_proxy {
                    Some(vp) => vp.read_bulk_descriptor_slice(&desc, 0, expected),
                    None => Err(e),
                })
            {
                if bytes.len() == expected {
                    return Some(TextureMipData {
                        width,
                        height,
                        format,
                        bytes,
                    });
                }
            }
        } else if fallback.is_none() {
            fallback = Some((width, height, desc, expected));
        }
    }

    if let Some((width, height, desc, expected)) = fallback {
        if let Ok(bytes) = iostore
            .read_bulk_descriptor_slice(&desc, 0, expected)
            .or_else(|e| match virtual_proxy {
                Some(vp) => vp.read_bulk_descriptor_slice(&desc, 0, expected),
                None => Err(e),
            })
        {
            if bytes.len() == expected {
                return Some(TextureMipData {
                    width,
                    height,
                    format,
                    bytes,
                });
            }
        }
    }
    None
}

/// Reads a high-res (512–1024 px) `UTexture2D` mip (either Virtual Texture via
/// `read_texture2d_vt_mip_with_iostore` or non-VT mip chain via `read_bulk_descriptor_slice`)
/// using an explicit [`IoStoreBulkReader`] (and optional [`VirtualStreamProxy`]).
/// Returns `(mip, is_virtual_texture)`.
pub(crate) fn read_texture_mip_with_reader<R: MemoryReader>(
    iostore: &mut IoStoreBulkReader,
    virtual_proxy: Option<&VirtualStreamProxy>,
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader
        .read_u64(tex_ptr + TEX2D_PLATFORM_DATA)
        .filter(|&p| is_valid_user_range(p, 0x38))?;
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        if let Ok(mip) =
            iostore.read_texture2d_vt_mip_with_iostore(reader, exe_base, tex_ptr, layer_index, max_dim)
        {
            return Some((mip, true));
        }
        if let Some(proxy) = virtual_proxy {
            if let Some(mip) =
                read_vt_mip_via_proxy(proxy, reader, exe_base, vt_ptr, layer_index, max_dim)
            {
                return Some((mip, true));
            }
        }
    }
    if layer_index > 0 {
        return None;
    }
    read_non_vt_mip_with_iostore(iostore, virtual_proxy, reader, exe_base, platform, max_dim)
        .map(|mip| (mip, false))
}

/// Process-wide texture IoStore fallback entry point used by `cache_tex.rs`.
pub(crate) fn try_read_texture_mip_iostore<R: MemoryReader>(
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    let mut guard = global_iostore().lock().ok()?;
    let proxy = global_virtual_proxy();
    if guard.container_count() == 0 && proxy.is_none() {
        return None;
    }
    read_texture_mip_with_reader(
        &mut guard,
        proxy,
        reader,
        exe_base,
        tex_ptr,
        layer_index,
        max_dim,
    )
}

// ---------------------------------------------------------------------------
// Offline Unit Tests (Oodle path discovery, decompressor fail-closed, virtual proxy HTTP Range)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use ark_ue_bridge::live_mesh::iostore_bulk::{CompressedBlockEntry, OffsetAndLength};

    use super::*;

    fn build_uncompressed_utoc(chunk_id: IoChunkId, payload: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let block_size = format::DEFAULT_COMPRESSION_BLOCK_SIZE;
        let mut blocks = Vec::new();
        let mut ucas = Vec::new();
        let mut pos = 0usize;
        while pos < payload.len() {
            let take = (payload.len() - pos).min(block_size as usize);
            blocks.push(CompressedBlockEntry {
                offset: ucas.len() as u64,
                compressed_size: take as u32,
                uncompressed_size: take as u32,
                compression_method_index: 0,
            });
            ucas.extend_from_slice(&payload[pos..pos + take]);
            pos += take;
        }
        let mut utoc = vec![0u8; format::UTOC_HEADER_SIZE];
        utoc[0..16].copy_from_slice(&format::UTOC_MAGIC);
        utoc[0x10] = format::UTOC_VERSION_V8;
        utoc[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
        utoc[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes()); // entry_count
        utoc[0x1C..0x20].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
        utoc[0x20..0x24]
            .copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
        utoc[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
        utoc[0x28..0x2C]
            .copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
        utoc[0x2C..0x30].copy_from_slice(&block_size.to_le_bytes());
        utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
        utoc[0x54..0x58].copy_from_slice(&0u32.to_le_bytes()); // linear lookup (no seeds)
        utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
        utoc[0x60..0x64].copy_from_slice(&0u32.to_le_bytes());

        utoc.extend_from_slice(&chunk_id.raw);
        let ol = OffsetAndLength {
            offset: 0,
            length: payload.len() as u64,
        };
        utoc.extend_from_slice(&ol.encode());
        for blk in &blocks {
            utoc.extend_from_slice(&blk.encode());
        }
        (utoc, ucas)
    }

    #[test]
    fn oodle_search_candidates_include_exe_dir_and_thirdparty_oodle() {
        let exe_dir = Path::new("/game/ShooterGame/Binaries/Win64");
        let paks_dir = Path::new("/game/ShooterGame/Content/Paks");
        let env_dll = Path::new("/custom/oo2core_9_win64.dll");
        let cands = oodle_dll_search_candidates(Some(exe_dir), Some(paks_dir), Some(env_dll));
        assert_eq!(cands[0], env_dll);
        assert!(cands.iter().any(|p| p == &exe_dir.join("oo2core_9_win64.dll")));
        assert!(cands
            .iter()
            .any(|p| p == Path::new("/game/Engine/Binaries/ThirdParty/Oodle/Win64/oo2core_9_win64.dll")));
        assert!(cands
            .iter()
            .any(|p| p == Path::new("/game/Engine/Binaries/ThirdParty/Oodle/oo2core_9_win64.dll")));
    }

    #[test]
    fn decompress_iostore_block_handles_none_and_fails_closed_on_unknown() {
        let raw = vec![0xAAu8, 0xBB, 0xCC, 0xDD];
        assert_eq!(decompress_iostore_block("None", &raw, 4).unwrap(), raw);
        assert_eq!(decompress_iostore_block("", &raw, 4).unwrap(), raw);
        assert!(decompress_iostore_block("None", &raw, 8).is_err());
        assert!(decompress_iostore_block("Zstd", &raw, 4).is_err());
        assert!(decompress_iostore_block("Oodle", &[], 4).is_err());
        assert!(decompress_iostore_block("Oodle", &raw, 0).is_err());
    }

    #[test]
    fn discover_paks_dir_respects_env_override_and_relative_layout() {
        let base = std::env::temp_dir().join(format!(
            "ark_oodle_iostore_test_{}",
            std::process::id()
        ));
        let exe_dir = base.join("ShooterGame").join("Binaries").join("Win64");
        let paks_dir = base.join("ShooterGame").join("Content").join("Paks");
        let override_dir = base.join("CustomPaks");
        let _ = std::fs::create_dir_all(&exe_dir);
        let _ = std::fs::create_dir_all(&paks_dir);
        let _ = std::fs::create_dir_all(&override_dir);

        assert_eq!(
            discover_paks_dir_from(Some(&exe_dir), Some(&override_dir), false),
            Some(override_dir.clone())
        );
        let rel = discover_paks_dir_from(Some(&exe_dir), None, false)
            .expect("relative ShooterGame/Content/Paks");
        assert_eq!(
            rel.canonicalize().unwrap(),
            paks_dir.canonicalize().unwrap()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtual_stream_proxy_serves_http_206_range_slice() {
        let chunk_id = IoChunkId::new(0x1122_3344_5566_7788, 0, IoChunkType::BulkData);
        let payload: Vec<u8> = (0..4096u32).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        let (utoc, ucas) = build_uncompressed_utoc(chunk_id, &payload);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost");
        let addr = listener.local_addr().unwrap();
        let ucas_srv = ucas.clone();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 1024];
            let n = sock.read(&mut req_buf).unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]);
            assert!(req.contains("GET /ucas/pakchunk99-Windows HTTP/1.1"));
            assert!(req.contains("Range: bytes=0-4095"));
            let resp_hdr = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                ucas_srv.len()
            );
            sock.write_all(resp_hdr.as_bytes()).unwrap();
            sock.write_all(&ucas_srv).unwrap();
            sock.flush().unwrap();
        });

        let ep = VirtualStreamEndpoint::parse(&format!("http://{addr}")).unwrap();
        let mut proxy = VirtualStreamProxy::new(ep);
        proxy
            .mount_utoc_bytes("pakchunk99-Windows", &utoc)
            .expect("mount virtual utoc");

        let desc = BulkDataDescriptor::from_iostore(
            chunk_id,
            128,
            1024,
            format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE,
        );
        let slice = proxy
            .read_bulk_descriptor_slice(&desc, 64, 256)
            .expect("HTTP 206 slice");
        assert_eq!(slice, payload[192..448]);
        handle.join().unwrap();
    }
}
