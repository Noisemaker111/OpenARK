//! Async HTTPS tile fetcher, disk cache, GDI+ BGRA8 decoder, and UE4 `UTexture2D` uploader
//! (`CreateMiniMapTexture` / `LockMiniMapTexture` / `UnLockMiniMapTexture`) with `RF_RootSet`
//! lifecycle safety and automatic native-texture / vector-grid fallback.

use crate::game::field::{UObjectBase_ObjectFlags, UTexture_Resource};
use crate::map::settings::MapImageryMode;
use crate::ue::{sym, wide};
use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const SERVER_HOST: &str = "gameservers.noisemakerjon.com";
const SERVER_PORT: u16 = 443;
const MAX_TILE_BYTES: usize = 48 * 1024 * 1024;
const MAX_META_BYTES: usize = 64 * 1024;
const MAX_UPLOAD_DIM: u32 = 4096;
/// Full map zoom from which the sharp picture replaces the overview. The textures have no mips,
/// so the large one would shimmer when the whole map is in view.
const DETAIL_ZOOM: f32 = 2.0;
/// Upload slot of the sharp terrain picture, beside the two `mode_key`s.
const DETAIL_KEY: u8 = 2;

/// `EObjectFlags::RF_RootSet` prevents UE4 GC from collecting our transient `UTexture2D`.
const RF_ROOT_SET: u32 = 0x0000_0080;
/// `EResourceLockMode::RLM_WriteOnly` / `LOCK_READ_WRITE` used by `LockMiniMapTexture`.
const LOCK_READ_WRITE: u32 = 2;

const SYM_CREATE_MINIMAP_TEX: &str = "?CreateMiniMapTexture@@YAPEAVUTexture2D@@HH@Z";
const SYM_LOCK_MINIMAP_TEX: &str = "?LockMiniMapTexture@@YAPEAVFColor@@PEAVUTexture2D@@I@Z";
const SYM_UNLOCK_MINIMAP_TEX: &str = "?UnLockMiniMapTexture@@YAXPEAVUTexture2D@@_N@Z";

type CreateMiniMapTexFn = unsafe extern "system" fn(i32, i32) -> *mut c_void;
type LockMiniMapTexFn = unsafe extern "system" fn(*mut c_void, u32) -> *mut u8;
type UnlockMiniMapTexFn = unsafe extern "system" fn(*mut c_void, bool);

struct TexFns {
    create: Option<CreateMiniMapTexFn>,
    lock: Option<LockMiniMapTexFn>,
    unlock: Option<UnlockMiniMapTexFn>,
}

static TEX_FNS: OnceLock<TexFns> = OnceLock::new();

pub(crate) fn init() {
    let _ = TEX_FNS.get_or_init(|| unsafe {
        TexFns {
            create: sym(SYM_CREATE_MINIMAP_TEX).map(|a| std::mem::transmute(a)),
            lock: sym(SYM_LOCK_MINIMAP_TEX).map(|a| std::mem::transmute(a)),
            unlock: sym(SYM_UNLOCK_MINIMAP_TEX).map(|a| std::mem::transmute(a)),
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileMeta {
    pub uv_min: [f32; 2],
    pub uv_max: [f32; 2],
}

impl Default for TileMeta {
    fn default() -> Self {
        Self { uv_min: [0.0, 0.0], uv_max: [1.0, 1.0] }
    }
}

/// Exact UV bounds of GPS `(Lon 0..100, Lat 0..100)` inside Wildcard's shared `pagesTop`
/// parchment map template (`pagesTopSnow_Drawn_MAP_BC`, `RagMap_SE_REV`, `MapAberrationTwitchCon`,
/// `T_PagesTop_GPSExtinction_D_1024x1024`, `GenesisHandmadeMapV1`, `Gen2_Map`):
///   Lon 10..90 = 0.1143..0.9048 (step 0.09881/10 deg) => Lon 0 = 0.0155, Lon 100 = 1.0036
///   Lat 10..90 = 0.1162..0.8926 (step 0.09705/10 deg) => Lat 0 = 0.0191, Lat 100 = 0.9897
/// Mirrors `PARCHMENT_GPS_RECT` in `tools/gen-map-art.ts`.
pub const PARCHMENT_TILE_META: TileMeta = TileMeta {
    uv_min: [0.0155, 0.0191],
    uv_max: [1.0036, 0.9897],
};

/// Returns the calibrated `TileMeta` mapping rectified `[0..1]` GPS UV (`0..100` deg) onto the
/// raw cooked ARK `NativeMap` texture for `map_name` so players, beds, death bags, grid lines,
/// and region labels align with `0.0°` error on both raw parchment and rectified terrain tiles.
pub fn native_map_tile_meta(map_name: &str) -> TileMeta {
    let lower = map_name.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower == "theisland"
        || lower.starts_with("theisland_")
        || lower.contains("ragnarok")
        || lower.contains("aberration")
        || lower.contains("extinction")
        || lower.contains("genesis")
        || lower.contains("gen2")
    {
        PARCHMENT_TILE_META
    } else {
        TileMeta::default()
    }
}

/// Maps normalized GPS UV `(u, v)` (`lon/100`, `lat/100`) into texture-space UV using `meta`.
#[inline]
pub fn map_gps_uv_to_tile_uv(u: f32, v: f32, meta: TileMeta) -> [f32; 2] {
    let su = meta.uv_max[0] - meta.uv_min[0];
    let sv = meta.uv_max[1] - meta.uv_min[1];
    [meta.uv_min[0] + u * su, meta.uv_min[1] + v * sv]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileSource {
    CustomStylized,
    CustomTerrain,
    NativeMap,
    VectorGrid,
}

#[derive(Clone, Copy, Debug)]
pub struct ResolvedTile {
    pub tex_res: usize,
    pub meta: TileMeta,
    #[cfg_attr(not(test), allow(dead_code))]
    pub source: TileSource,
}

struct DecodedTile {
    map_name: String,
    key: u8,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    meta: TileMeta,
}

struct UploadedTile {
    tex_obj: usize,
    tex_res: usize,
    meta: TileMeta,
}

struct TileManager {
    active_map: String,
    in_flight: HashSet<(String, u8)>,
    pending_upload: Vec<DecodedTile>,
    uploaded: HashMap<u8, UploadedTile>,
}

impl TileManager {
    fn new() -> Self {
        Self {
            active_map: String::new(),
            in_flight: HashSet::new(),
            pending_upload: Vec::new(),
            uploaded: HashMap::new(),
        }
    }
}

static MANAGER: OnceLock<Mutex<TileManager>> = OnceLock::new();

fn manager() -> &'static Mutex<TileManager> {
    MANAGER.get_or_init(|| Mutex::new(TileManager::new()))
}

fn mode_key(mode: MapImageryMode) -> u8 {
    match mode {
        MapImageryMode::Stylized => 0,
        MapImageryMode::Terrain => 1,
    }
}

/// The pictures that can fill a slot, best first. `relief` is baked from the map's own level files
/// (`tools/gen-map-art-terrain.ts`) and covers GPS 0..100 exactly.
fn art_names(key: u8) -> &'static [&'static str] {
    match key {
        0 => &["stylized"],
        1 => &["relief", "terrain"],
        _ => &["relief_detail"],
    }
}

/// Sanitizes a map name into a safe filesystem & URL slug.
pub fn sanitize_map_slug(map_name: &str) -> String {
    let clean: String = map_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean.is_empty() { "TheIsland".into() } else { clean }
}

pub fn cache_dir_for(map_name: &str) -> PathBuf {
    crate::exe_dir()
        .join("ark-payload")
        .join("map-cache")
        .join(sanitize_map_slug(map_name))
}

/// Parses optional `/maps-art/<map>_meta.json` (`{"uv_min":[0,0],"uv_max":[1,1]}`).
pub fn parse_tile_meta(raw: &str) -> TileMeta {
    let mut meta = TileMeta::default();
    if let Some(arr) = extract_pair(raw, "\"uv_min\"") {
        meta.uv_min = arr;
    }
    if let Some(arr) = extract_pair(raw, "\"uv_max\"") {
        meta.uv_max = arr;
    }
    if meta.uv_max[0] <= meta.uv_min[0] || meta.uv_max[1] <= meta.uv_min[1] {
        return TileMeta::default();
    }
    meta
}

fn extract_pair(raw: &str, key: &str) -> Option<[f32; 2]> {
    let idx = raw.find(key)?;
    let rest = &raw[idx + key.len()..];
    let lb = rest.find('[')?;
    let rb = rest[lb + 1..].find(']')?;
    let inside = &rest[lb + 1..lb + 1 + rb];
    let mut it = inside.split(',').map(|s| s.trim().parse::<f32>().ok());
    let a = it.next()??;
    let b = it.next()??;
    if a.is_finite() && b.is_finite() { Some([a, b]) } else { None }
}

/// Pure gate determining whether remote tile fetches are permitted.
pub fn should_fetch_tiles(map_ui_enabled: bool) -> bool {
    map_ui_enabled
}

/// Requests async download/decode for `(map_name, mode)` if not already loaded or in flight.
/// No-op when custom map UI is opted out (guarantees 0 bytes of map tiles downloaded).
pub fn ensure_requested(map_name: &str, mode: MapImageryMode) {
    request(map_name, mode_key(mode));
}

fn request(map_name: &str, mk: u8) {
    if !should_fetch_tiles(crate::hud::custom_map_ui_enabled()) {
        return;
    }
    let slug = sanitize_map_slug(map_name);
    let mut mgr = match manager().lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if mgr.active_map != slug {
        // Defer GPU texture release to Game Thread inside `resolve_texture_resource`.
        mgr.in_flight.retain(|(m, _)| m == &slug);
    }
    if mgr.active_map == slug && mgr.uploaded.contains_key(&mk) {
        return;
    }
    if !mgr.in_flight.insert((slug.clone(), mk)) {
        return;
    }
    drop(mgr);

    let cache_dir = cache_dir_for(&slug);
    let _ = std::thread::Builder::new()
        .name(format!("ark-tile-{slug}"))
        .spawn(move || {
            fetch_and_decode(&slug, mk, &cache_dir);
        });
}

fn fetch_and_decode(slug: &str, key: u8, cache_dir: &Path) {
    let _ = std::fs::create_dir_all(cache_dir);
    let Some((name, bytes)) = art_names(key)
        .iter()
        .find_map(|name| Some((*name, cached_or_fetched(slug, name, cache_dir)?)))
    else {
        return;
    };
    // Baked relief is rectified already; only the older pictures ship GPS bounds.
    let meta = if name.starts_with("relief") { TileMeta::default() } else { fetch_meta(slug, cache_dir) };

    if let Some((w, h, bgra)) = decode_image_bgra8(&bytes) {
        if let Ok(mut mgr) = manager().lock() {
            mgr.pending_upload.push(DecodedTile {
                map_name: slug.to_string(),
                key,
                width: w,
                height: h,
                bgra,
                meta,
            });
        }
    }
}

fn fetch_meta(slug: &str, cache_dir: &Path) -> TileMeta {
    let meta_path = cache_dir.join(format!("{slug}_meta.json"));
    if let Ok(s) = std::fs::read_to_string(&meta_path) {
        parse_tile_meta(&s)
    } else if let Ok(bytes) = https_get(&format!("/maps-art/{slug}_meta.json"), MAX_META_BYTES) {
        let _ = std::fs::write(&meta_path, &bytes);
        parse_tile_meta(&String::from_utf8_lossy(&bytes))
    } else {
        TileMeta::default()
    }
}

fn cached_or_fetched(slug: &str, name: &str, cache_dir: &Path) -> Option<Vec<u8>> {
    // Versioned local cache filename invalidates older dark-slate tiles automatically after v9 upgrade.
    let img_path = cache_dir.join(format!("{slug}_{name}_v2.png"));
    if let Ok(cached) = std::fs::read(&img_path) {
        return Some(cached);
    }
    // Try both lowercase and original slug conventions on `/maps-art/`.
    let lower = slug.to_ascii_lowercase();
    let paths = [
        format!("/maps-art/{slug}_{name}.png"),
        format!("/maps-art/{lower}_{name}.png"),
        format!("/maps-art/{slug}_{name}.jpg"),
        format!("/maps-art/{lower}_{name}.jpg"),
    ];
    let bytes = paths.iter().find_map(|p| https_get(p, MAX_TILE_BYTES).ok().filter(|b| b.len() >= 128))?;
    let _ = std::fs::write(&img_path, &bytes);
    Some(bytes)
}

/// Resolves the best available map texture on the Game Thread:
/// 1. Requested rectified custom tile (`CustomTerrain` vibrant relief or `CustomStylized` clean parchment)
///    fetched asynchronously once and cached on disk (`[0..1]` exact GPS alignment).
/// 2. Immediate zero-hitch fallback to local cooked ARK official `pagesTop` map texture
///    (`pagesTopSnow_Drawn_MAP_BC`, `RagMap_SE_REV`, `MapAberrationTwitchCon`,
///    `T_PagesTop_GPSExtinction_D_1024x1024`, `GenesisHandmadeMapV1`, `Gen2_Map`) calibrated via
///    `native_map_tile_meta(map_name)` for `0.0°` GPS alignment.
/// 3. Live `APrimalWorldSettings` native map texture pointer (also GPS-calibrated) or vector grid.
pub fn resolve_texture_resource(
    map_name: &str,
    mode: MapImageryMode,
    native_fallback_res: usize,
) -> ResolvedTile {
    if !crate::hud::custom_map_ui_enabled() {
        return fallback_tile(map_name, native_fallback_res);
    }
    let slug = sanitize_map_slug(map_name);
    ensure_requested(&slug, mode);

    let mut mgr = match manager().lock() {
        Ok(g) => g,
        Err(_) => {
            return local_or_fallback_tile(map_name, native_fallback_res);
        }
    };

    if mgr.active_map != slug {
        unsafe { unpin_uploaded(&mut mgr.uploaded) };
        mgr.pending_upload.retain(|d| d.map_name == slug);
        mgr.active_map = slug.clone();
    }

    let pending: Vec<DecodedTile> = std::mem::take(&mut mgr.pending_upload);
    for tile in pending {
        if tile.map_name != slug {
            continue;
        }
        if let Some(uploaded) = unsafe { upload_bgra8_texture(tile.width, tile.height, &tile.bgra, tile.meta) } {
            if let Some(prev) = mgr.uploaded.insert(tile.key, uploaded) {
                unsafe { clear_root_set(prev.tex_obj) };
            }
            crate::log(&format!(
                "map/tiles: uploaded {} {} ({}x{})",
                tile.map_name,
                art_names(tile.key)[0],
                tile.width,
                tile.height
            ));
        }
    }

    let want = mode_key(mode);
    if let Some(u) = mgr.uploaded.get(&want) {
        return ResolvedTile {
            tex_res: u.tex_res,
            meta: u.meta,
            source: match mode {
                MapImageryMode::Stylized => TileSource::CustomStylized,
                MapImageryMode::Terrain => TileSource::CustomTerrain,
            },
        };
    }
    let other = 1 - want;
    let other_tile = mgr.uploaded.get(&other).map(|u| ResolvedTile {
        tex_res: u.tex_res,
        meta: u.meta,
        source: if other == 0 { TileSource::CustomStylized } else { TileSource::CustomTerrain },
    });
    drop(mgr);

    // Immediate calibrated local cooked ARK parchment fallback (zero hitch while custom tile loads,
    // and guarantees toggling `T` to Stylized never stays stuck showing Terrain).
    let local = local_or_fallback_tile(map_name, native_fallback_res);
    if local.tex_res >= 0x10000 {
        return local;
    }

    other_tile.unwrap_or(local)
}

/// [`resolve_texture_resource`] for the full map at `zoom`: zoomed in on terrain, the sharp
/// picture once it has loaded.
pub fn resolve_zoomed_resource(
    map_name: &str,
    mode: MapImageryMode,
    native_fallback_res: usize,
    zoom: f32,
) -> ResolvedTile {
    let overview = resolve_texture_resource(map_name, mode, native_fallback_res);
    if mode != MapImageryMode::Terrain || zoom < DETAIL_ZOOM || overview.source != TileSource::CustomTerrain {
        return overview;
    }
    request(map_name, DETAIL_KEY);
    let Ok(mgr) = manager().lock() else { return overview };
    mgr.uploaded.get(&DETAIL_KEY).map_or(overview, |u| ResolvedTile {
        tex_res: u.tex_res,
        meta: u.meta,
        source: TileSource::CustomTerrain,
    })
}

fn local_or_fallback_tile(map_name: &str, native_fallback_res: usize) -> ResolvedTile {
    // Always pass `terrain = true` to `resolve_local_map_tex` so The Island resolves the 2048x2048
    // `pagesTopSnow_Drawn_MAP_BC` texture matching `PARCHMENT_TILE_META` (not the 768x768 `SpawnMapFilled`).
    let cooked_res = crate::hud::ark_ui::resolve_local_map_tex(map_name, true);
    if cooked_res >= 0x10000 {
        return ResolvedTile {
            tex_res: cooked_res,
            meta: native_map_tile_meta(map_name),
            source: TileSource::NativeMap,
        };
    }
    fallback_tile(map_name, native_fallback_res)
}

fn fallback_tile(map_name: &str, native_fallback_res: usize) -> ResolvedTile {
    if native_fallback_res >= 0x10000 {
        ResolvedTile {
            tex_res: native_fallback_res,
            meta: native_map_tile_meta(map_name),
            source: TileSource::NativeMap,
        }
    } else {
        ResolvedTile {
            tex_res: 0,
            meta: TileMeta::default(),
            source: TileSource::VectorGrid,
        }
    }
}

/// Clears `RF_RootSet` on all transient map textures so UE4 GC can reclaim them on
/// map unload or `ark_payload_deactivate_v1` hot-swap.
pub fn release_all() {
    if let Ok(mut mgr) = manager().lock() {
        unsafe { unpin_uploaded(&mut mgr.uploaded) };
        mgr.pending_upload.clear();
        mgr.in_flight.clear();
        mgr.active_map.clear();
    }
}

#[cfg(test)]
pub(crate) fn in_flight_count() -> usize {
    manager().lock().map(|m| m.in_flight.len()).unwrap_or(0)
}

unsafe fn unpin_uploaded(map: &mut HashMap<u8, UploadedTile>) {
    for (_, u) in map.drain() {
        unsafe { clear_root_set(u.tex_obj) };
    }
}

unsafe fn clear_root_set(tex_obj: usize) {
    if tex_obj >= 0x10000 {
        let flags_ptr = (tex_obj + UObjectBase_ObjectFlags) as *mut u32;
        unsafe { *flags_ptr &= !RF_ROOT_SET };
    }
}

unsafe fn upload_bgra8_texture(width: u32, height: u32, bgra: &[u8], meta: TileMeta) -> Option<UploadedTile> {
    let f = TEX_FNS.get()?;
    let (create, lock, unlock) = (f.create?, f.lock?, f.unlock?);
    if width == 0 || height == 0 || bgra.len() < (width as usize * height as usize * 4) {
        return None;
    }
    let tex = unsafe { create(width as i32, height as i32) };
    if (tex as usize) < 0x10000 {
        return None;
    }
    // Pin against UE4 GC while active.
    let flags_ptr = ((tex as usize) + UObjectBase_ObjectFlags) as *mut u32;
    unsafe { *flags_ptr |= RF_ROOT_SET };

    let dst = unsafe { lock(tex, LOCK_READ_WRITE) };
    if (dst as usize) < 0x10000 {
        unsafe { *flags_ptr &= !RF_ROOT_SET };
        return None;
    }
    let bytes = width as usize * height as usize * 4;
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), dst, bytes);
        unlock(tex, true);
    }
    let tex_res = unsafe { *((tex as usize + UTexture_Resource) as *const usize) };
    if tex_res < 0x10000 {
        unsafe { *flags_ptr &= !RF_ROOT_SET };
        return None;
    }
    Some(UploadedTile { tex_obj: tex as usize, tex_res, meta })
}

/// Downsamples an oversized BGRA8 image by 2x box filter until both dimensions <= `max_dim`.
pub fn clamp_bgra8_dimensions(mut w: u32, mut h: u32, mut bgra: Vec<u8>, max_dim: u32) -> (u32, u32, Vec<u8>) {
    while w > max_dim || h > max_dim {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let mut out = vec![0u8; nw as usize * nh as usize * 4];
        for y in 0..nh {
            for x in 0..nw {
                let sx = (x * 2).min(w - 1);
                let sy = (y * 2).min(h - 1);
                let sx1 = (sx + 1).min(w - 1);
                let sy1 = (sy + 1).min(h - 1);
                let idx = |px: u32, py: u32| (py as usize * w as usize + px as usize) * 4;
                let i00 = idx(sx, sy);
                let i10 = idx(sx1, sy);
                let i01 = idx(sx, sy1);
                let i11 = idx(sx1, sy1);
                let di = (y as usize * nw as usize + x as usize) * 4;
                for c in 0..4 {
                    let sum = bgra[i00 + c] as u32
                        + bgra[i10 + c] as u32
                        + bgra[i01 + c] as u32
                        + bgra[i11 + c] as u32;
                    out[di + c] = (sum / 4) as u8;
                }
            }
        }
        w = nw;
        h = nh;
        bgra = out;
    }
    (w, h, bgra)
}

// ============================================================================
// Off-thread PNG/JPG decoder via GDI+ (`gdiplus.dll` + `ole32.dll`)
// ============================================================================

#[repr(C)]
struct GdiplusStartupInput {
    gdiplus_version: u32,
    debug_event_callback: usize,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[repr(C)]
struct BitmapData {
    width: u32,
    height: u32,
    stride: i32,
    pixel_format: i32,
    scan0: *mut u8,
    reserved: usize,
}

const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
const IMAGE_LOCK_MODE_READ: u32 = 1;
const GMEM_MOVEABLE: u32 = 0x0002;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(hmem: *mut c_void) -> i32;
    fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
}

struct GdiPlusApi {
    create_bitmap_from_stream: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    get_image_width: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    get_image_height: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    lock_bits: unsafe extern "system" fn(*mut c_void, *const GpRect, u32, i32, *mut BitmapData) -> i32,
    unlock_bits: unsafe extern "system" fn(*mut c_void, *mut BitmapData) -> i32,
    dispose_image: unsafe extern "system" fn(*mut c_void) -> i32,
    create_stream_on_hglobal: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32,
}

static GDIPLUS: OnceLock<Option<GdiPlusApi>> = OnceLock::new();

fn gdiplus() -> Option<&'static GdiPlusApi> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    GDIPLUS
        .get_or_init(|| unsafe {
            let gp = LoadLibraryW(wide("gdiplus.dll").as_ptr());
            let ole = LoadLibraryW(wide("ole32.dll").as_ptr());
            if gp.is_null() || ole.is_null() {
                return None;
            }
            let startup: unsafe extern "system" fn(*mut usize, *const GdiplusStartupInput, *mut c_void) -> i32 =
                std::mem::transmute(GetProcAddress(gp, b"GdiplusStartup\0".as_ptr())?);
            let mut token: usize = 0;
            let input = GdiplusStartupInput {
                gdiplus_version: 1,
                debug_event_callback: 0,
                suppress_background_thread: 0,
                suppress_external_codecs: 0,
            };
            if startup(&mut token, &input, std::ptr::null_mut()) != 0 {
                return None;
            }
            Some(GdiPlusApi {
                create_bitmap_from_stream: std::mem::transmute(
                    GetProcAddress(gp, b"GdipCreateBitmapFromStream\0".as_ptr())?,
                ),
                get_image_width: std::mem::transmute(GetProcAddress(gp, b"GdipGetImageWidth\0".as_ptr())?),
                get_image_height: std::mem::transmute(GetProcAddress(gp, b"GdipGetImageHeight\0".as_ptr())?),
                lock_bits: std::mem::transmute(GetProcAddress(gp, b"GdipBitmapLockBits\0".as_ptr())?),
                unlock_bits: std::mem::transmute(GetProcAddress(gp, b"GdipBitmapUnlockBits\0".as_ptr())?),
                dispose_image: std::mem::transmute(GetProcAddress(gp, b"GdipDisposeImage\0".as_ptr())?),
                create_stream_on_hglobal: std::mem::transmute(
                    GetProcAddress(ole, b"CreateStreamOnHGlobal\0".as_ptr())?,
                ),
            })
        })
        .as_ref()
}

/// Decodes PNG or JPEG bytes off-thread into tightly packed `BGRA8` (`PF_B8G8R8A8`).
fn decode_image_bgra8(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let api = gdiplus()?;
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if hmem.is_null() {
            return None;
        }
        let dst = GlobalLock(hmem);
        if dst.is_null() {
            GlobalFree(hmem);
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
        GlobalUnlock(hmem);

        let mut stream: *mut c_void = std::ptr::null_mut();
        if (api.create_stream_on_hglobal)(hmem, 1, &mut stream) != 0 || stream.is_null() {
            GlobalFree(hmem);
            return None;
        }

        let mut bitmap: *mut c_void = std::ptr::null_mut();
        let st = (api.create_bitmap_from_stream)(stream, &mut bitmap);
        // Release IStream (vtable slot 2: Release).
        let vtbl = *(stream as *const *const usize);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
        release(stream);
        if st != 0 || bitmap.is_null() {
            return None;
        }

        let mut w = 0u32;
        let mut h = 0u32;
        if (api.get_image_width)(bitmap, &mut w) != 0
            || (api.get_image_height)(bitmap, &mut h) != 0
            || w == 0
            || h == 0
            || w > 8192
            || h > 8192
        {
            (api.dispose_image)(bitmap);
            return None;
        }

        let rect = GpRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        let mut bd = BitmapData {
            width: 0,
            height: 0,
            stride: 0,
            pixel_format: 0,
            scan0: std::ptr::null_mut(),
            reserved: 0,
        };
        let mut out = Vec::new();
        if (api.lock_bits)(bitmap, &rect, IMAGE_LOCK_MODE_READ, PIXEL_FORMAT_32BPP_ARGB, &mut bd) == 0
            && !bd.scan0.is_null()
        {
            let row_bytes = w as usize * 4;
            out.resize(row_bytes * h as usize, 0);
            for y in 0..h as usize {
                let src_row = bd.scan0.offset(y as isize * bd.stride as isize);
                std::ptr::copy_nonoverlapping(src_row, out.as_mut_ptr().add(y * row_bytes), row_bytes);
            }
            (api.unlock_bits)(bitmap, &mut bd);
        }
        (api.dispose_image)(bitmap);
        if out.is_empty() {
            return None;
        }
        Some(clamp_bgra8_dimensions(w, h, out, MAX_UPLOAD_DIM))
    }
}

// ============================================================================
// Shared off-thread HTTPS GET via dynamically loaded `winhttp.dll`
// ============================================================================

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

struct WinHttpApi {
    open: unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> *mut c_void,
    set_timeouts: unsafe extern "system" fn(*mut c_void, i32, i32, i32, i32) -> i32,
    connect: unsafe extern "system" fn(*mut c_void, *const u16, u16, u32) -> *mut c_void,
    open_request: unsafe extern "system" fn(
        *mut c_void,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const *const u16,
        u32,
    ) -> *mut c_void,
    send_request: unsafe extern "system" fn(*mut c_void, *const u16, u32, *mut c_void, u32, u32, usize) -> i32,
    receive_response: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    query_headers: unsafe extern "system" fn(*mut c_void, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32,
    query_data_available: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    read_data: unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32) -> i32,
    close_handle: unsafe extern "system" fn(*mut c_void) -> i32,
}

static WINHTTP: OnceLock<Option<WinHttpApi>> = OnceLock::new();

fn winhttp() -> Option<&'static WinHttpApi> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    WINHTTP
        .get_or_init(|| unsafe {
            let m = LoadLibraryW(wide("winhttp.dll").as_ptr());
            if m.is_null() {
                return None;
            }
            Some(WinHttpApi {
                open: std::mem::transmute(GetProcAddress(m, b"WinHttpOpen\0".as_ptr())?),
                set_timeouts: std::mem::transmute(GetProcAddress(m, b"WinHttpSetTimeouts\0".as_ptr())?),
                connect: std::mem::transmute(GetProcAddress(m, b"WinHttpConnect\0".as_ptr())?),
                open_request: std::mem::transmute(GetProcAddress(m, b"WinHttpOpenRequest\0".as_ptr())?),
                send_request: std::mem::transmute(GetProcAddress(m, b"WinHttpSendRequest\0".as_ptr())?),
                receive_response: std::mem::transmute(GetProcAddress(m, b"WinHttpReceiveResponse\0".as_ptr())?),
                query_headers: std::mem::transmute(GetProcAddress(m, b"WinHttpQueryHeaders\0".as_ptr())?),
                query_data_available: std::mem::transmute(
                    GetProcAddress(m, b"WinHttpQueryDataAvailable\0".as_ptr())?,
                ),
                read_data: std::mem::transmute(GetProcAddress(m, b"WinHttpReadData\0".as_ptr())?),
                close_handle: std::mem::transmute(GetProcAddress(m, b"WinHttpCloseHandle\0".as_ptr())?),
            })
        })
        .as_ref()
}

/// Performs an off-thread HTTPS GET against `https://gameservers.noisemakerjon.com<path>`.
pub(crate) fn https_get(path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    https_get_from(SERVER_HOST, path, max_bytes)
}

/// Off-thread HTTPS GET against `https://<host><path>` (WinHTTP follows HTTPS redirects, which
/// GitHub release downloads use).
pub(crate) fn https_get_from(host: &str, path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let api = winhttp().ok_or_else(|| "winhttp.dll unavailable".to_string())?;
    let ua = wide("ark-render-map/1.0");
    let host = wide(host);
    let verb = wide("GET");
    let wpath = wide(path);

    unsafe {
        let sess = (api.open)(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if sess.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        (api.set_timeouts)(sess, 4000, 4000, 5000, 8000);
        let conn = (api.connect)(sess, host.as_ptr(), SERVER_PORT, 0);
        if conn.is_null() {
            (api.close_handle)(sess);
            return Err("WinHttpConnect failed".into());
        }
        let req = (api.open_request)(
            conn,
            verb.as_ptr(),
            wpath.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            (api.close_handle)(conn);
            (api.close_handle)(sess);
            return Err("WinHttpOpenRequest failed".into());
        }

        let res = (|| -> Result<Vec<u8>, String> {
            if (api.send_request)(req, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0) == 0 {
                return Err("WinHttpSendRequest failed".into());
            }
            if (api.receive_response)(req, std::ptr::null_mut()) == 0 {
                return Err("WinHttpReceiveResponse failed".into());
            }
            let mut status: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            if (api.query_headers)(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_len,
                std::ptr::null_mut(),
            ) == 0
                || status != 200
            {
                return Err(format!("HTTP {status}"));
            }

            let mut out = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if (api.query_data_available)(req, &mut avail) == 0 {
                    return Err("WinHttpQueryDataAvailable failed".into());
                }
                if avail == 0 {
                    break;
                }
                if out.len() + avail as usize > max_bytes {
                    return Err("response exceeds max_bytes".into());
                }
                let start = out.len();
                out.resize(start + avail as usize, 0);
                let mut read_n: u32 = 0;
                if (api.read_data)(req, out.as_mut_ptr().add(start), avail, &mut read_n) == 0 {
                    return Err("WinHttpReadData failed".into());
                }
                out.truncate(start + read_n as usize);
            }
            Ok(out)
        })();

        (api.close_handle)(req);
        (api.close_handle)(conn);
        (api.close_handle)(sess);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_meta_parses_uv_bounds_and_rejects_inverted() {
        let m = parse_tile_meta(r#"{"uv_min": [0.05, 0.1], "uv_max": [0.95, 0.9]}"#);
        assert!((m.uv_min[0] - 0.05).abs() < 1e-5);
        assert!((m.uv_max[1] - 0.9).abs() < 1e-5);

        let bad = parse_tile_meta(r#"{"uv_min": [0.9, 0.9], "uv_max": [0.1, 0.1]}"#);
        assert_eq!(bad, TileMeta::default());
    }

    #[test]
    fn map_slug_sanitizes_paths_and_special_chars() {
        assert_eq!(sanitize_map_slug("TheIsland"), "TheIsland");
        assert_eq!(sanitize_map_slug("../Ragnarok?listen"), "Ragnaroklisten");
        assert_eq!(sanitize_map_slug("///"), "TheIsland");
    }

    #[test]
    fn fallback_chain_prefers_native_over_vector_grid() {
        let native = fallback_tile("TheIsland", 0x1234_5678);
        assert_eq!(native.source, TileSource::NativeMap);
        assert_eq!(native.meta, PARCHMENT_TILE_META);

        let grid = fallback_tile("TheIsland", 0);
        assert_eq!(grid.source, TileSource::VectorGrid);
        assert_eq!(grid.meta, TileMeta::default());
    }

    #[test]
    fn native_map_tile_meta_calibrates_all_six_maps_and_aligns_10_to_90_grid() {
        for map in ["TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2"] {
            assert_eq!(
                native_map_tile_meta(map),
                PARCHMENT_TILE_META,
                "expected calibrated pagesTop TileMeta for {map}"
            );
        }
        assert_eq!(native_map_tile_meta("CustomModArena"), TileMeta::default());

        // Verify exact 10..90 grid alignment on The Island's raw pagesTopSnow_Drawn_MAP_BC:
        // Measured Lon 10..90 = 0.1143..0.9048, Lat 10..90 = 0.1162..0.8926.
        let meta = native_map_tile_meta("TheIsland");
        let [u10, v10] = map_gps_uv_to_tile_uv(0.1, 0.1, meta);
        let [u50, v50] = map_gps_uv_to_tile_uv(0.5, 0.5, meta);
        let [u90, v90] = map_gps_uv_to_tile_uv(0.9, 0.9, meta);
        assert!((u10 - 0.11431).abs() < 1e-4, "Lon 10 UV mismatch: {u10}");
        assert!((v10 - 0.11616).abs() < 1e-4, "Lat 10 UV mismatch: {v10}");
        assert!((u50 - 0.50955).abs() < 1e-4, "Lon 50 UV mismatch: {u50}");
        assert!((v50 - 0.50440).abs() < 1e-4, "Lat 50 UV mismatch: {v50}");
        assert!((u90 - 0.90479).abs() < 1e-4, "Lon 90 UV mismatch: {u90}");
        assert!((v90 - 0.89264).abs() < 1e-4, "Lat 90 UV mismatch: {v90}");

        // Rectified custom terrain PNGs use identity [0..1] TileMeta so GPS 10..90 -> 0.1..0.9 directly.
        let [ru10, rv10] = map_gps_uv_to_tile_uv(0.1, 0.1, TileMeta::default());
        let [ru90, rv90] = map_gps_uv_to_tile_uv(0.9, 0.9, TileMeta::default());
        assert!((ru10 - 0.1).abs() < 1e-6 && (rv10 - 0.1).abs() < 1e-6);
        assert!((ru90 - 0.9).abs() < 1e-6 && (rv90 - 0.9).abs() < 1e-6);
    }

    #[test]
    fn bgra8_downsample_clamps_to_max_dim() {
        let mut src = vec![0u8; 4 * 4 * 4];
        for px in src.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 40, 80, 255]);
        }
        let (w, h, dst) = clamp_bgra8_dimensions(4, 4, src, 2);
        assert_eq!((w, h), (2, 2));
        assert_eq!(dst.len(), 2 * 2 * 4);
        assert_eq!(&dst[0..4], &[20, 40, 80, 255]);
    }
}
