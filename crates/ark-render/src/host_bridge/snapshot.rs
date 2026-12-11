//! Offline binary ASE UE 4.5 world snapshot capture & byte-exact reload (`ARK_RENDERER_SNAPSHOT_OUT`).
//!
//! Captures one full live world snapshot (header + camera + static meshes + ISM + skeletal meshes
//! + lights + landscape tiles) to disk so Vulkan renderer & regression tests can replay a real
//! ASE frame in `<1 s` offline without repeatedly launching `ShooterGame.exe`.

use std::fmt;
use std::path::{Path, PathBuf};

use super::abi::{
    ASE_ENGINE_FLAVOR, ASE_PARITY_MAGIC, ASE_PARITY_VERSION, AseBoneMatrixPod,
    AseLandscapeLayerPod, AseLandscapeSurfacePod, AseMaterialPbrPod, AseSkeletalLod0Pod,
    AseSkeletalSkinningPod, AseTextureMipPod, CameraSnapshot, HOST_ABI_VERSION,
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, LiveSceneLightingPod,
    LiveWorldParitySubmission, LiveWorldSubmission, SCENE_LIGHTING_HAS_WATER_LEVEL,
    SkeletalMeshPod, StaticMeshInstancePod, TransformPod, WorldSnapshotHeader,
};
use super::d3d11_interop::{
    AcquiredBackbufferIdentity, AseFrameReceipt, AsePresentMode, FallbackReason, PresentOutcome,
    VulkanCompletionStatus,
};
use super::extract::{AseLiveSceneCache, MAX_TOTAL_TEXTURE_BYTES};

/// Environment variable naming the output file for a one-shot live world snapshot capture.
pub const SNAPSHOT_OUT_ENV: &str = "ARK_RENDERER_SNAPSHOT_OUT";
/// FourCC magic `'ARKW'` identifying a binary ASE/ASA world snapshot file.
pub const SNAPSHOT_MAGIC: [u8; 4] = *b"ARKW";
/// Binary snapshot format version (`4` embeds explicit [`AsePresentMode`] and optional verified
/// [`AseFrameReceipt`] so snapshots always report `ObserverOnly` vs `DirectD3d11BeforeSlate` vs
/// `FailedClosed`; `1`, `2`, and `3` remain readable and decode as `ObserverOnly`).
pub const SNAPSHOT_VERSION: u32 = 4;
/// Safety cap on any single POD array count loaded from disk.
pub const MAX_SNAPSHOT_ITEMS_PER_STREAM: usize = 1 << 20;
/// Safety cap on resident texture mip bytes loaded from disk (`64 MiB`).
pub const MAX_SNAPSHOT_TEXTURE_BYTES: usize = MAX_TOTAL_TEXTURE_BYTES;

const HEADER_PREFIX_LEN: usize = 4 + 4 + 4 + 4 + 8; // magic + version + flavor + reserved + checksum

#[derive(Debug)]
pub enum SnapshotError {
    Io(std::io::Error),
    Truncated,
    BadMagic([u8; 4]),
    UnsupportedVersion(u32),
    ChecksumMismatch { expected: u64, actual: u64 },
    InvalidCount(&'static str, u32),
    TrailingBytes(usize),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "snapshot I/O error: {e}"),
            Self::Truncated => write!(f, "snapshot buffer truncated"),
            Self::BadMagic(m) => write!(f, "invalid snapshot magic {m:?} (expected {:?})", SNAPSHOT_MAGIC),
            Self::UnsupportedVersion(v) => write!(f, "unsupported snapshot version {v} (expected {SNAPSHOT_VERSION})"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "snapshot checksum mismatch: expected {expected:#018x}, got {actual:#018x}")
            }
            Self::InvalidCount(kind, n) => write!(f, "snapshot {kind} count {n} exceeds limit"),
            Self::TrailingBytes(n) => write!(f, "snapshot contains {n} unexpected trailing byte(s)"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<std::io::Error> for SnapshotError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Pure env resolver so default-off gating is unit-testable without mutating process env.
pub fn snapshot_out_path_from(env_val: Option<&str>) -> Option<PathBuf> {
    env_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Returns `Some(path)` only when `ARK_RENDERER_SNAPSHOT_OUT` is explicitly set and non-empty.
pub fn snapshot_out_path() -> Option<PathBuf> {
    let v = std::env::var(SNAPSHOT_OUT_ENV).ok();
    snapshot_out_path_from(v.as_deref())
}

/// Owned, self-contained ASE UE 4.5 world snapshot that round-trips byte-for-byte on disk
/// and borrows straight into an ABI-3 [`LiveWorldSubmission`] for offline Vulkan replay.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedWorldSnapshot {
    pub engine_flavor: u32,
    pub world: WorldSnapshotHeader,
    pub camera: CameraSnapshot,
    pub exe_base: u64,
    pub water_level_z: f64,
    pub has_water_level: bool,
    pub scene_lighting: LiveSceneLightingPod,
    pub statics: Vec<StaticMeshInstancePod>,
    pub ism: Vec<InstancedStaticMeshBatchPod>,
    pub skeletal: Vec<SkeletalMeshPod>,
    pub lights: Vec<LightPod>,
    pub landscapes: Vec<LandscapeTilePod>,
    pub materials: Vec<AseMaterialPbrPod>,
    pub textures: Vec<AseTextureMipPod>,
    pub texture_bytes: Vec<u8>,
    pub landscape_surfaces: Vec<AseLandscapeSurfacePod>,
    pub landscape_layers: Vec<AseLandscapeLayerPod>,
    pub skeletal_skins: Vec<AseSkeletalSkinningPod>,
    pub skeletal_bones: Vec<AseBoneMatrixPod>,
    pub skeletal_lods: Vec<AseSkeletalLod0Pod>,
    /// Explicit ASE present mode active when this snapshot was captured (`ObserverOnly` by default
    /// whenever synchronized 3D-before-Slate cutover is not armed or ready).
    pub present_mode: AsePresentMode,
    /// Optional verified per-frame receipt captured alongside this snapshot.
    pub frame_receipt: Option<AseFrameReceipt>,
}

impl CapturedWorldSnapshot {
    /// Captures an owned snapshot directly from a live [`AseLiveSceneCache`] in explicit
    /// [`AsePresentMode::ObserverOnly`] mode.
    pub fn from_cache(
        cache: &AseLiveSceneCache,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> Self {
        Self::from_cache_with_mode(
            cache,
            world,
            camera,
            exe_base,
            water_level_z,
            AsePresentMode::ObserverOnly,
            None,
        )
    }

    /// Captures an owned snapshot from a live [`AseLiveSceneCache`] tagged with the active
    /// [`AsePresentMode`] and latest [`AseFrameReceipt`].
    pub fn from_cache_with_mode(
        cache: &AseLiveSceneCache,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
        present_mode: AsePresentMode,
        frame_receipt: Option<AseFrameReceipt>,
    ) -> Self {
        let mut scene_lighting = cache.scene_lighting;
        if let Some(wz) = water_level_z {
            if wz.is_finite() {
                scene_lighting.present_flags |= SCENE_LIGHTING_HAS_WATER_LEVEL;
                scene_lighting.water_level_z = wz as f32;
            }
        }
        Self {
            engine_flavor: ASE_ENGINE_FLAVOR,
            world,
            camera,
            exe_base,
            water_level_z: water_level_z.unwrap_or(0.0),
            has_water_level: water_level_z.is_some(),
            scene_lighting,
            statics: cache.statics.clone(),
            ism: cache.ism.clone(),
            skeletal: cache.skeletal.clone(),
            lights: cache.lights.clone(),
            landscapes: cache.landscapes.clone(),
            materials: cache.materials.clone(),
            textures: cache.textures.clone(),
            texture_bytes: cache.texture_bytes.clone(),
            landscape_surfaces: cache.landscape_surfaces.clone(),
            landscape_layers: cache.landscape_layers.clone(),
            skeletal_skins: cache.skeletal_skins.clone(),
            skeletal_bones: cache.skeletal_bones.clone(),
            skeletal_lods: cache.skeletal_lods.clone(),
            present_mode,
            frame_receipt,
        }
    }

    /// Borrows this owned snapshot into a zero-copy ABI-3 [`LiveWorldSubmission`] ready for
    /// `HostSession::submit_live_world`.
    pub fn as_submission(&self) -> LiveWorldSubmission {
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world: self.world,
            camera: self.camera,
            statics: self.statics.as_slice().into(),
            ism: self.ism.as_slice().into(),
            skeletal: self.skeletal.as_slice().into(),
            lights: self.lights.as_slice().into(),
            landscapes: self.landscapes.as_slice().into(),
            exe_base: self.exe_base,
            water_level_z: self.water_level_z,
            has_water_level: u32::from(self.has_water_level),
            _pad2: 0,
            scene_lighting: self.scene_lighting,
        }
    }

    /// Borrows this owned snapshot into a zero-copy [`LiveWorldParitySubmission`] carrying both
    /// the ABI-3 base submission and all captured ASE visual-parity streams for offline replay.
    pub fn as_parity_submission(&self) -> LiveWorldParitySubmission {
        LiveWorldParitySubmission {
            base: self.as_submission(),
            parity_magic: ASE_PARITY_MAGIC,
            parity_version: ASE_PARITY_VERSION,
            materials: self.materials.as_slice().into(),
            textures: self.textures.as_slice().into(),
            texture_bytes: self.texture_bytes.as_slice().into(),
            landscape_surfaces: self.landscape_surfaces.as_slice().into(),
            landscape_layers: self.landscape_layers.as_slice().into(),
            skeletal_skins: self.skeletal_skins.as_slice().into(),
            skeletal_bones: self.skeletal_bones.as_slice().into(),
            skeletal_lods: self.skeletal_lods.as_slice().into(),
        }
    }

    /// Encodes this snapshot into a canonical, checksummed little-endian binary payload.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(
            512 + self.statics.len() * 112
                + self.ism.len() * 128
                + self.skeletal.len() * 128
                + self.lights.len() * 136
                + self.landscapes.len() * 184
                + self.materials.len() * 152
                + self.textures.len() * 68
                + self.texture_bytes.len()
                + self.landscape_surfaces.len() * 208
                + self.landscape_layers.len() * 48
                + self.skeletal_skins.len() * 36
                + self.skeletal_bones.len() * 48
                + self.skeletal_lods.len() * 116,
        );

        write_world(&mut payload, &self.world);
        write_camera(&mut payload, &self.camera);
        write_u64(&mut payload, self.exe_base);
        write_f64(&mut payload, self.water_level_z);
        write_u32(&mut payload, u32::from(self.has_water_level));
        write_u32(&mut payload, self.statics.len() as u32);
        write_u32(&mut payload, self.ism.len() as u32);
        write_u32(&mut payload, self.skeletal.len() as u32);
        write_u32(&mut payload, self.lights.len() as u32);
        write_u32(&mut payload, self.landscapes.len() as u32);

        for s in &self.statics {
            write_static(&mut payload, s);
        }
        for i in &self.ism {
            write_ism(&mut payload, i);
        }
        for sk in &self.skeletal {
            write_skeletal(&mut payload, sk);
        }
        for l in &self.lights {
            write_light(&mut payload, l);
        }
        for t in &self.landscapes {
            write_landscape(&mut payload, t);
        }
        write_scene_lighting(&mut payload, &self.scene_lighting);

        // Version 3: ASE UE 4.5 visual-parity streams (materials, resident texture mips,
        // landscape heightmap/weightmap surfaces & layers, skeletal skinning & LOD0 buffers).
        write_u32(&mut payload, self.materials.len() as u32);
        write_u32(&mut payload, self.textures.len() as u32);
        write_u32(&mut payload, self.texture_bytes.len() as u32);
        write_u32(&mut payload, self.landscape_surfaces.len() as u32);
        write_u32(&mut payload, self.landscape_layers.len() as u32);
        write_u32(&mut payload, self.skeletal_skins.len() as u32);
        write_u32(&mut payload, self.skeletal_bones.len() as u32);
        write_u32(&mut payload, self.skeletal_lods.len() as u32);
        for m in &self.materials {
            write_material(&mut payload, m);
        }
        for t in &self.textures {
            write_texture_mip(&mut payload, t);
        }
        payload.extend_from_slice(&self.texture_bytes);
        for s in &self.landscape_surfaces {
            write_landscape_surface(&mut payload, s);
        }
        for l in &self.landscape_layers {
            write_landscape_layer(&mut payload, l);
        }
        for sk in &self.skeletal_skins {
            write_skeletal_skin(&mut payload, sk);
        }
        for b in &self.skeletal_bones {
            write_bone_matrix(&mut payload, b);
        }
        for lod in &self.skeletal_lods {
            write_skeletal_lod0(&mut payload, lod);
        }

        // Version 4: explicit present mode & optional verified AseFrameReceipt.
        write_u32(&mut payload, self.present_mode as u32);
        match self.frame_receipt {
            Some(r) => {
                write_u8(&mut payload, 1);
                write_frame_receipt(&mut payload, &r);
            }
            None => {
                write_u8(&mut payload, 0);
            }
        }

        let checksum = fnv1a_64(&payload);
        let mut out = Vec::with_capacity(HEADER_PREFIX_LEN + payload.len());
        out.extend_from_slice(&SNAPSHOT_MAGIC);
        write_u32(&mut out, SNAPSHOT_VERSION);
        write_u32(&mut out, self.engine_flavor);
        write_u32(&mut out, 0);
        write_u64(&mut out, checksum);
        out.extend_from_slice(&payload);
        out
    }

    /// Decodes and validates a binary snapshot payload (magic, version, FNV-1a checksum, bounds).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SnapshotError> {
        if bytes.len() < HEADER_PREFIX_LEN {
            return Err(SnapshotError::Truncated);
        }
        let magic: [u8; 4] = bytes[0..4].try_into().unwrap();
        if magic != SNAPSHOT_MAGIC {
            return Err(SnapshotError::BadMagic(magic));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if !(1..=SNAPSHOT_VERSION).contains(&version) {
            return Err(SnapshotError::UnsupportedVersion(version));
        }
        let engine_flavor = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let expected_checksum = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let payload = &bytes[HEADER_PREFIX_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if expected_checksum != actual_checksum {
            return Err(SnapshotError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cur = Cursor::new(payload);
        let world = read_world(&mut cur)?;
        let camera = read_camera(&mut cur)?;
        let exe_base = cur.read_u64()?;
        let water_level_z = cur.read_f64()?;
        let has_water_level = cur.read_u32()? != 0;
        let n_statics = check_count("statics", cur.read_u32()?)?;
        let n_ism = check_count("ism", cur.read_u32()?)?;
        let n_skeletal = check_count("skeletal", cur.read_u32()?)?;
        let n_lights = check_count("lights", cur.read_u32()?)?;
        let n_landscapes = check_count("landscapes", cur.read_u32()?)?;

        let mut statics = Vec::with_capacity(n_statics);
        for _ in 0..n_statics {
            statics.push(read_static(&mut cur)?);
        }
        let mut ism = Vec::with_capacity(n_ism);
        for _ in 0..n_ism {
            ism.push(read_ism(&mut cur)?);
        }
        let mut skeletal = Vec::with_capacity(n_skeletal);
        for _ in 0..n_skeletal {
            skeletal.push(read_skeletal(&mut cur)?);
        }
        let mut lights = Vec::with_capacity(n_lights);
        for _ in 0..n_lights {
            lights.push(read_light(&mut cur)?);
        }
        let mut landscapes = Vec::with_capacity(n_landscapes);
        for _ in 0..n_landscapes {
            landscapes.push(read_landscape(&mut cur)?);
        }
        let scene_lighting = if version >= 2 {
            read_scene_lighting(&mut cur)?
        } else {
            let mut sl = LiveSceneLightingPod::default();
            if has_water_level && water_level_z.is_finite() {
                sl.present_flags |= SCENE_LIGHTING_HAS_WATER_LEVEL;
                sl.water_level_z = water_level_z as f32;
            }
            sl
        };

        let (
            materials,
            textures,
            texture_bytes,
            landscape_surfaces,
            landscape_layers,
            skeletal_skins,
            skeletal_bones,
            skeletal_lods,
        ) = if version >= 3 {
            let n_materials = check_count("materials", cur.read_u32()?)?;
            let n_textures = check_count("textures", cur.read_u32()?)?;
            let n_tex_bytes_u32 = cur.read_u32()?;
            let n_tex_bytes = n_tex_bytes_u32 as usize;
            if n_tex_bytes > MAX_SNAPSHOT_TEXTURE_BYTES {
                return Err(SnapshotError::InvalidCount("texture_bytes", n_tex_bytes_u32));
            }
            let n_land_surfaces = check_count("landscape_surfaces", cur.read_u32()?)?;
            let n_land_layers = check_count("landscape_layers", cur.read_u32()?)?;
            let n_skel_skins = check_count("skeletal_skins", cur.read_u32()?)?;
            let n_skel_bones = check_count("skeletal_bones", cur.read_u32()?)?;
            let n_skel_lods = check_count("skeletal_lods", cur.read_u32()?)?;

            let mut materials = Vec::with_capacity(n_materials);
            for _ in 0..n_materials {
                materials.push(read_material(&mut cur)?);
            }
            let mut textures = Vec::with_capacity(n_textures);
            for _ in 0..n_textures {
                textures.push(read_texture_mip(&mut cur)?);
            }
            let texture_bytes = cur.take_vec(n_tex_bytes)?;
            for t in &textures {
                let end = t
                    .byte_offset
                    .checked_add(u64::from(t.byte_len))
                    .ok_or(SnapshotError::Truncated)?;
                if end > texture_bytes.len() as u64 {
                    return Err(SnapshotError::Truncated);
                }
            }
            let mut landscape_surfaces = Vec::with_capacity(n_land_surfaces);
            for _ in 0..n_land_surfaces {
                landscape_surfaces.push(read_landscape_surface(&mut cur)?);
            }
            let mut landscape_layers = Vec::with_capacity(n_land_layers);
            for _ in 0..n_land_layers {
                landscape_layers.push(read_landscape_layer(&mut cur)?);
            }
            let mut skeletal_skins = Vec::with_capacity(n_skel_skins);
            for _ in 0..n_skel_skins {
                skeletal_skins.push(read_skeletal_skin(&mut cur)?);
            }
            let mut skeletal_bones = Vec::with_capacity(n_skel_bones);
            for _ in 0..n_skel_bones {
                skeletal_bones.push(read_bone_matrix(&mut cur)?);
            }
            let mut skeletal_lods = Vec::with_capacity(n_skel_lods);
            for _ in 0..n_skel_lods {
                skeletal_lods.push(read_skeletal_lod0(&mut cur)?);
            }
            (
                materials,
                textures,
                texture_bytes,
                landscape_surfaces,
                landscape_layers,
                skeletal_skins,
                skeletal_bones,
                skeletal_lods,
            )
        } else {
            (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        };

        let (present_mode, frame_receipt) = if version >= 4 {
            let mode_raw = cur.read_u32()?;
            let mode = AsePresentMode::from_u32(mode_raw).unwrap_or(AsePresentMode::ObserverOnly);
            let has_receipt = cur.read_u8()? != 0;
            let receipt = if has_receipt {
                Some(read_frame_receipt(&mut cur)?)
            } else {
                None
            };
            (mode, receipt)
        } else {
            (AsePresentMode::ObserverOnly, None)
        };

        if !cur.is_empty() {
            return Err(SnapshotError::TrailingBytes(cur.remaining()));
        }

        Ok(Self {
            engine_flavor,
            world,
            camera,
            exe_base,
            water_level_z,
            has_water_level,
            scene_lighting,
            statics,
            ism,
            skeletal,
            lights,
            landscapes,
            materials,
            textures,
            texture_bytes,
            landscape_surfaces,
            landscape_layers,
            skeletal_skins,
            skeletal_bones,
            skeletal_lods,
            present_mode,
            frame_receipt,
        })
    }

    /// Writes this snapshot atomically to `path` (creates parent dirs, writes `.tmp`, then renames).
    pub fn write_to_path(&self, path: &Path) -> Result<usize, SnapshotError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = self.to_bytes();
        let tmp = path.with_extension("arkw.tmp");
        std::fs::write(&tmp, &bytes)?;
        if std::fs::rename(&tmp, path).is_err() {
            // Fallback on Windows if destination exists.
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path)?;
        }
        Ok(bytes.len())
    }

    /// Reads and validates a binary snapshot file from disk.
    pub fn read_from_path(path: &Path) -> Result<Self, SnapshotError> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }
}

/// One-shot capture coordinator wired into `hook_begin_rendering_view_family`.
///
/// Stays completely dormant (`0` work) when `ARK_RENDERER_SNAPSHOT_OUT` is unset; when set,
/// waits until incremental actor discovery finishes (or `fallback_after_frames` frames elapse),
/// dumps one snapshot atomically, and disarms itself.
#[derive(Debug, Clone)]
pub struct SnapshotCaptureLatch {
    target_path: Option<PathBuf>,
    captured: bool,
    frames_seen: u64,
    fallback_after_frames: u64,
    last_world_ptr: u64,
    last_captured_entities: usize,
    live_captures: u32,
}

impl SnapshotCaptureLatch {
    pub fn new(target_path: Option<PathBuf>) -> Self {
        Self {
            target_path,
            captured: false,
            frames_seen: 0,
            fallback_after_frames: 120,
            last_world_ptr: 0,
            last_captured_entities: 0,
            live_captures: 0,
        }
    }

    pub fn from_env() -> Self {
        Self::new(snapshot_out_path())
    }

    #[inline]
    pub fn is_pending(&self) -> bool {
        self.target_path.is_some() && !self.captured
    }

    #[inline]
    pub fn has_captured(&self) -> bool {
        self.captured
    }

    #[inline]
    pub fn is_armed_for_live(&self) -> bool {
        self.target_path.is_some() && self.live_captures < 8
    }

    /// Live-runtime capture that skips empty transition worlds and upgrades the snapshot when a
    /// richer world (e.g. `TheIsland` after `Entry` / sublevel streaming) finishes discovery.
    /// Always tags the snapshot with the explicit active [`AsePresentMode`] and [`AseFrameReceipt`].
    /// Bounded to at most 8 atomic rewrites so steady-state overhead is `0`.
    pub fn maybe_capture_live(
        &mut self,
        cache: &AseLiveSceneCache,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> Option<Result<(PathBuf, usize), SnapshotError>> {
        self.maybe_capture_live_with_mode(
            cache,
            world,
            camera,
            exe_base,
            water_level_z,
            AsePresentMode::ObserverOnly,
            None,
        )
    }

    pub fn maybe_capture_live_with_mode(
        &mut self,
        cache: &AseLiveSceneCache,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
        present_mode: AsePresentMode,
        frame_receipt: Option<AseFrameReceipt>,
    ) -> Option<Result<(PathBuf, usize), SnapshotError>> {
        let path = self.target_path.as_ref()?;
        if self.live_captures >= 8 {
            return None;
        }
        if world.world_ptr != self.last_world_ptr {
            self.last_world_ptr = world.world_ptr;
            self.frames_seen = 0;
        }
        self.frames_seen += 1;
        let total_entities = cache.statics.len()
            + cache.ism.len()
            + cache.skeletal.len()
            + cache.lights.len()
            + cache.landscapes.len();
        let ready = cache.is_discovery_complete() || self.frames_seen >= self.fallback_after_frames;
        if !ready {
            return None;
        }
        if self.captured {
            // Only upgrade if the live world grew materially richer (e.g. Entry -> TheIsland or streamed sublevels).
            if total_entities <= self.last_captured_entities {
                return None;
            }
            if !cache.is_discovery_complete() {
                return None;
            }
        }
        let snap = CapturedWorldSnapshot::from_cache_with_mode(
            cache,
            world,
            camera,
            exe_base,
            water_level_z,
            present_mode,
            frame_receipt,
        );
        self.captured = true;
        self.last_captured_entities = total_entities;
        self.live_captures += 1;
        match snap.write_to_path(path) {
            Ok(n) => Some(Ok((path.clone(), n))),
            Err(e) => Some(Err(e)),
        }
    }

    /// Attempts to capture a snapshot on the current frame. Returns `Some(Ok((path, bytes)))`
    /// on the single frame that writes the snapshot, `Some(Err(err))` on write failure, or `None`
    /// when inactive / already captured / still waiting for discovery.
    pub fn maybe_capture(
        &mut self,
        cache: &AseLiveSceneCache,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> Option<Result<(PathBuf, usize), SnapshotError>> {
        let path = self.target_path.as_ref()?;
        if self.captured {
            return None;
        }
        self.frames_seen += 1;
        if !cache.is_discovery_complete() && self.frames_seen < self.fallback_after_frames {
            return None;
        }
        let snap = CapturedWorldSnapshot::from_cache(cache, world, camera, exe_base, water_level_z);
        self.captured = true;
        match snap.write_to_path(path) {
            Ok(n) => Some(Ok((path.clone(), n))),
            Err(e) => Some(Err(e)),
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic little-endian binary helpers & FNV-1a integrity checksum
// ---------------------------------------------------------------------------

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn check_count(kind: &'static str, n: u32) -> Result<usize, SnapshotError> {
    let count = n as usize;
    if count > MAX_SNAPSHOT_ITEMS_PER_STREAM {
        return Err(SnapshotError::InvalidCount(kind, n));
    }
    Ok(count)
}

#[inline]
fn write_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}
#[inline]
fn write_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn write_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_transform(out: &mut Vec<u8>, t: &TransformPod) {
    for &v in &t.rotation_xyzw {
        write_f64(out, v);
    }
    for &v in &t.translation_xyz {
        write_f64(out, v);
    }
    for &v in &t.scale_xyz {
        write_f64(out, v);
    }
}

fn write_world(out: &mut Vec<u8>, w: &WorldSnapshotHeader) {
    write_u64(out, w.world_ptr);
    write_u64(out, w.persistent_level_ptr);
    write_u64(out, w.levels_data_ptr);
    write_u32(out, w.level_count);
    write_u64(out, w.scene_ptr);
    write_u64(out, w.physics_scene_ptr);
    write_u64(out, w.net_driver_ptr);
    write_f64(out, w.time_seconds);
}

fn write_camera(out: &mut Vec<u8>, c: &CameraSnapshot) {
    for &v in &c.origin {
        write_f64(out, v);
    }
    for &v in &c.projection {
        write_f64(out, v);
    }
    for &v in &c.view {
        write_f64(out, v);
    }
}

fn write_static(out: &mut Vec<u8>, s: &StaticMeshInstancePod) {
    write_u64(out, s.component_ptr);
    write_u64(out, s.static_mesh_ptr);
    write_transform(out, &s.transform);
    write_f32(out, s.bounds_scale);
    write_i32(out, s.visibility_id);
    write_u8(out, s.visible);
    write_u8(out, s.hidden_in_game);
}

fn write_ism(out: &mut Vec<u8>, i: &InstancedStaticMeshBatchPod) {
    write_u64(out, i.component_ptr);
    write_u64(out, i.static_mesh_ptr);
    write_transform(out, &i.transform);
    write_u64(out, i.instance_data_ptr);
    write_u32(out, i.instance_count);
    write_u32(out, i.custom_data_floats);
    write_u64(out, i.custom_data_ptr);
    write_u32(out, i.custom_data_len);
    write_u8(out, i.visible);
    write_u8(out, i.hidden_in_game);
}

fn write_skeletal(out: &mut Vec<u8>, sk: &SkeletalMeshPod) {
    write_u64(out, sk.component_ptr);
    write_u64(out, sk.skinned_asset_ptr);
    write_u64(out, sk.anim_instance_ptr);
    write_transform(out, &sk.transform);
    write_u64(out, sk.bone_buffer_ptr);
    write_u32(out, sk.bone_count);
    write_u32(out, sk.read_buffer_index);
    write_f32(out, sk.global_anim_rate_scale);
    write_u8(out, sk.vis_based_anim_tick_opt);
    write_u8(out, sk.visible);
    write_u8(out, sk.hidden_in_game);
}

fn write_light(out: &mut Vec<u8>, l: &LightPod) {
    write_u64(out, l.component_ptr);
    write_transform(out, &l.transform);
    write_f32(out, l.intensity);
    out.extend_from_slice(&l.color_bgra);
    for &v in &l.color_linear {
        write_f32(out, v);
    }
    write_f32(out, l.temperature);
    write_f32(out, l.attenuation_radius);
    write_f32(out, l.inner_cone_angle);
    write_f32(out, l.outer_cone_angle);
    write_f32(out, l.light_source_angle);
    write_u8(out, l.cast_shadows);
    write_u8(out, l.use_temperature);
    write_u8(out, l.visible);
}

fn write_landscape(out: &mut Vec<u8>, t: &LandscapeTilePod) {
    write_u64(out, t.component_ptr);
    write_u64(out, t.heightmap_texture_ptr);
    write_transform(out, &t.transform);
    write_i32(out, t.section_base_x);
    write_i32(out, t.section_base_y);
    write_i32(out, t.component_size_quads);
    write_i32(out, t.subsection_size_quads);
    write_i32(out, t.num_subsections);
    for &v in &t.heightmap_scale_bias {
        write_f64(out, v);
    }
    for &v in &t.weightmap_scale_bias {
        write_f64(out, v);
    }
}

fn write_scene_lighting(out: &mut Vec<u8>, sl: &LiveSceneLightingPod) {
    write_u32(out, sl.present_flags);
    write_i32(out, sl.sun_atmosphere_index);
    for &v in &sl.sun_dir {
        write_f32(out, v);
    }
    write_f32(out, sl.sun_intensity);
    for &v in &sl.sun_color {
        write_f32(out, v);
    }
    write_f32(out, sl.sun_source_angle_deg);
    write_f32(out, sl.sky_intensity);
    for &v in &sl.sky_color {
        write_f32(out, v);
    }
    for &v in &sl.sky_lower_hemisphere_color {
        write_f32(out, v);
    }
    write_f32(out, sl.atmosphere_bottom_radius_km);
    write_f32(out, sl.atmosphere_height_km);
    write_f32(out, sl.rayleigh_scattering_scale);
    write_f32(out, sl.mie_scattering_scale);
    write_f32(out, sl.mie_anisotropy);
    for &v in &sl.sky_luminance_factor {
        write_f32(out, v);
    }
    write_f32(out, sl.aerial_perspective_scale);
    write_f32(out, sl.fog_density);
    write_f32(out, sl.fog_height_falloff);
    write_f32(out, sl.fog_max_opacity);
    write_f32(out, sl.fog_start_distance);
    for &v in &sl.fog_color {
        write_f32(out, v);
    }
    write_u32(out, sl.volumetric_fog_enabled);
    write_f32(out, sl.cloud_bottom_km);
    write_f32(out, sl.cloud_height_km);
    write_f32(out, sl.cloud_tracing_max_dist_km);
    write_f32(out, sl.cloud_planet_radius_km);
    write_f32(out, sl.exposure_ev100);
    write_f32(out, sl.exposure_min_brightness);
    write_f32(out, sl.exposure_max_brightness);
    write_f32(out, sl.post_process_priority);
    write_f32(out, sl.water_level_z);
    write_f32(out, sl.bloom_intensity);
    write_f32(out, sl.film_slope);
}

fn write_material(out: &mut Vec<u8>, m: &AseMaterialPbrPod) {
    write_u64(out, m.material_ptr);
    write_u64(out, m.parent_material_ptr);
    write_u64(out, m.root_material_ptr);
    write_u64(out, m.albedo_texture_ptr);
    write_u64(out, m.normal_texture_ptr);
    write_u64(out, m.orm_texture_ptr);
    write_u64(out, m.emissive_texture_ptr);
    write_u64(out, m.subsurface_texture_ptr);
    for &v in &m.base_color_tint {
        write_f32(out, v);
    }
    for &v in &m.emissive_color {
        write_f32(out, v);
    }
    for &v in &m.subsurface_color {
        write_f32(out, v);
    }
    write_f32(out, m.roughness_scalar);
    write_f32(out, m.metallic_scalar);
    write_f32(out, m.emissive_intensity);
    write_f32(out, m.normal_strength);
    write_f32(out, m.opacity_mask_clip_value);
    write_u8(out, m.material_domain);
    write_u8(out, m.blend_mode);
    write_u8(out, m.shading_model);
    write_u8(out, m.two_sided);
    write_u32(out, m.scalar_param_count);
    write_u32(out, m.vector_param_count);
    write_u32(out, m.texture_param_count);
    write_u32(out, m.param_flags);
}

fn write_texture_mip(out: &mut Vec<u8>, t: &AseTextureMipPod) {
    write_u64(out, t.texture_ptr);
    write_u64(out, t.mip_bulk_data_ptr);
    write_u64(out, t.byte_offset);
    write_u32(out, t.byte_len);
    write_u32(out, t.size_x);
    write_u32(out, t.size_y);
    write_u32(out, t.mip_size_x);
    write_u32(out, t.mip_size_y);
    write_u32(out, t.pixel_format);
    write_u32(out, t.mip_index);
    write_u32(out, t.mip_count);
    write_u32(out, t.resident_mips);
    write_u32(out, t.bulk_data_flags);
    write_u8(out, t.srgb);
    write_u8(out, t.compression_settings);
    write_u8(out, t.filter);
    write_u8(out, t.lod_group);
}

fn write_landscape_surface(out: &mut Vec<u8>, s: &AseLandscapeSurfacePod) {
    write_u64(out, s.component_ptr);
    write_u64(out, s.proxy_ptr);
    write_u64(out, s.material_ptr);
    write_u64(out, s.heightmap_texture_ptr);
    write_u64(out, s.xy_offsetmap_texture_ptr);
    write_i32(out, s.section_base_x);
    write_i32(out, s.section_base_y);
    write_i32(out, s.component_size_quads);
    write_i32(out, s.subsection_size_quads);
    write_i32(out, s.num_subsections);
    write_i32(out, s.forced_lod);
    write_f32(out, s.weightmap_subsection_offset);
    write_u32(out, s.layer_offset);
    write_u32(out, s.layer_count);
    write_u32(out, s.weightmap_texture_count);
    for &p in &s.weightmap_texture_ptrs {
        write_u64(out, p);
    }
    for &v in &s.heightmap_scale_bias {
        write_f64(out, v);
    }
    for &v in &s.weightmap_scale_bias {
        write_f64(out, v);
    }
}

fn write_landscape_layer(out: &mut Vec<u8>, l: &AseLandscapeLayerPod) {
    write_u64(out, l.layer_info_ptr);
    write_u64(out, l.weightmap_texture_ptr);
    write_u64(out, l.layer_name_hash);
    for &v in &l.debug_color {
        write_f32(out, v);
    }
    write_f32(out, l.hardness);
    write_u8(out, l.texture_index);
    write_u8(out, l.texture_channel);
    write_u8(out, l.no_weight_blend);
}

fn write_skeletal_skin(out: &mut Vec<u8>, sk: &AseSkeletalSkinningPod) {
    write_u64(out, sk.component_ptr);
    write_u64(out, sk.skeletal_mesh_ptr);
    write_u64(out, sk.master_pose_component_ptr);
    write_u32(out, sk.bone_matrix_offset);
    write_u32(out, sk.bone_matrix_count);
    write_u8(out, sk.source_kind);
    write_u8(out, sk.has_inv_bind_matrices);
    write_u8(out, sk.visible);
    write_u8(out, sk.hidden_in_game);
}

fn write_bone_matrix(out: &mut Vec<u8>, b: &AseBoneMatrixPod) {
    for row in &b.rows {
        for &v in row {
            write_f32(out, v);
        }
    }
}

fn write_skeletal_lod0(out: &mut Vec<u8>, lod: &AseSkeletalLod0Pod) {
    write_u64(out, lod.skeletal_mesh_ptr);
    write_u64(out, lod.resource_ptr);
    write_u64(out, lod.lod0_ptr);
    write_u64(out, lod.vertex_data_ptr);
    write_u64(out, lod.index_data_ptr);
    write_u32(out, lod.vertex_stride);
    write_u32(out, lod.num_vertices);
    write_u32(out, lod.num_tex_coords);
    write_u32(out, lod.index_count);
    write_u32(out, lod.index_stride);
    write_u32(out, lod.section_count);
    write_u32(out, lod.chunk_count);
    write_u32(out, lod.ref_bone_count);
    write_u32(out, lod.inv_bind_count);
    write_u32(out, lod.material_count);
    write_u32(out, lod.active_bone_count);
    write_u32(out, lod.max_bone_influences);
    write_u8(out, lod.extra_bone_influences);
    write_u8(out, lod.full_precision_uvs);
    write_u8(out, lod.needs_cpu_access);
    for &v in &lod.mesh_origin {
        write_f32(out, v);
    }
    for &v in &lod.mesh_extension {
        write_f32(out, v);
    }
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    const fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N], SnapshotError> {
        let end = self.pos.checked_add(N).ok_or(SnapshotError::Truncated)?;
        if end > self.buf.len() {
            return Err(SnapshotError::Truncated);
        }
        let arr: [u8; N] = self.buf[self.pos..end].try_into().unwrap();
        self.pos = end;
        Ok(arr)
    }
    fn read_u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.take::<1>()?[0])
    }
    fn read_i32(&mut self) -> Result<i32, SnapshotError> {
        Ok(i32::from_le_bytes(self.take::<4>()?))
    }
    fn read_u32(&mut self) -> Result<u32, SnapshotError> {
        Ok(u32::from_le_bytes(self.take::<4>()?))
    }
    fn read_f32(&mut self) -> Result<f32, SnapshotError> {
        Ok(f32::from_le_bytes(self.take::<4>()?))
    }
    fn read_u64(&mut self) -> Result<u64, SnapshotError> {
        Ok(u64::from_le_bytes(self.take::<8>()?))
    }
    fn read_f64(&mut self) -> Result<f64, SnapshotError> {
        Ok(f64::from_le_bytes(self.take::<8>()?))
    }
    fn take_vec(&mut self, len: usize) -> Result<Vec<u8>, SnapshotError> {
        let end = self.pos.checked_add(len).ok_or(SnapshotError::Truncated)?;
        if end > self.buf.len() {
            return Err(SnapshotError::Truncated);
        }
        let v = self.buf[self.pos..end].to_vec();
        self.pos = end;
        Ok(v)
    }
}

fn read_transform(cur: &mut Cursor<'_>) -> Result<TransformPod, SnapshotError> {
    Ok(TransformPod {
        rotation_xyzw: [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?, cur.read_f64()?],
        translation_xyz: [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?],
        scale_xyz: [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?],
    })
}

fn read_world(cur: &mut Cursor<'_>) -> Result<WorldSnapshotHeader, SnapshotError> {
    Ok(WorldSnapshotHeader {
        world_ptr: cur.read_u64()?,
        persistent_level_ptr: cur.read_u64()?,
        levels_data_ptr: cur.read_u64()?,
        level_count: cur.read_u32()?,
        _pad0: 0,
        scene_ptr: cur.read_u64()?,
        physics_scene_ptr: cur.read_u64()?,
        net_driver_ptr: cur.read_u64()?,
        time_seconds: cur.read_f64()?,
    })
}

fn read_camera(cur: &mut Cursor<'_>) -> Result<CameraSnapshot, SnapshotError> {
    let origin = [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?];
    let mut projection = [0.0f64; 16];
    for slot in &mut projection {
        *slot = cur.read_f64()?;
    }
    let mut view = [0.0f64; 16];
    for slot in &mut view {
        *slot = cur.read_f64()?;
    }
    Ok(CameraSnapshot {
        origin,
        projection,
        view,
    })
}

fn read_static(cur: &mut Cursor<'_>) -> Result<StaticMeshInstancePod, SnapshotError> {
    Ok(StaticMeshInstancePod {
        component_ptr: cur.read_u64()?,
        static_mesh_ptr: cur.read_u64()?,
        transform: read_transform(cur)?,
        bounds_scale: cur.read_f32()?,
        visibility_id: cur.read_i32()?,
        visible: cur.read_u8()?,
        hidden_in_game: cur.read_u8()?,
        _pad: [0; 6],
    })
}

fn read_ism(cur: &mut Cursor<'_>) -> Result<InstancedStaticMeshBatchPod, SnapshotError> {
    Ok(InstancedStaticMeshBatchPod {
        component_ptr: cur.read_u64()?,
        static_mesh_ptr: cur.read_u64()?,
        transform: read_transform(cur)?,
        instance_data_ptr: cur.read_u64()?,
        instance_count: cur.read_u32()?,
        custom_data_floats: cur.read_u32()?,
        custom_data_ptr: cur.read_u64()?,
        custom_data_len: cur.read_u32()?,
        visible: cur.read_u8()?,
        hidden_in_game: cur.read_u8()?,
        _pad: [0; 2],
    })
}

fn read_skeletal(cur: &mut Cursor<'_>) -> Result<SkeletalMeshPod, SnapshotError> {
    Ok(SkeletalMeshPod {
        component_ptr: cur.read_u64()?,
        skinned_asset_ptr: cur.read_u64()?,
        anim_instance_ptr: cur.read_u64()?,
        transform: read_transform(cur)?,
        bone_buffer_ptr: cur.read_u64()?,
        bone_count: cur.read_u32()?,
        read_buffer_index: cur.read_u32()?,
        global_anim_rate_scale: cur.read_f32()?,
        vis_based_anim_tick_opt: cur.read_u8()?,
        visible: cur.read_u8()?,
        hidden_in_game: cur.read_u8()?,
        _pad: 0,
    })
}

fn read_light(cur: &mut Cursor<'_>) -> Result<LightPod, SnapshotError> {
    Ok(LightPod {
        component_ptr: cur.read_u64()?,
        transform: read_transform(cur)?,
        intensity: cur.read_f32()?,
        color_bgra: cur.take::<4>()?,
        color_linear: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        temperature: cur.read_f32()?,
        attenuation_radius: cur.read_f32()?,
        inner_cone_angle: cur.read_f32()?,
        outer_cone_angle: cur.read_f32()?,
        light_source_angle: cur.read_f32()?,
        cast_shadows: cur.read_u8()?,
        use_temperature: cur.read_u8()?,
        visible: cur.read_u8()?,
        _pad: 0,
    })
}

fn read_landscape(cur: &mut Cursor<'_>) -> Result<LandscapeTilePod, SnapshotError> {
    Ok(LandscapeTilePod {
        component_ptr: cur.read_u64()?,
        heightmap_texture_ptr: cur.read_u64()?,
        transform: read_transform(cur)?,
        section_base_x: cur.read_i32()?,
        section_base_y: cur.read_i32()?,
        component_size_quads: cur.read_i32()?,
        subsection_size_quads: cur.read_i32()?,
        num_subsections: cur.read_i32()?,
        _pad0: 0,
        heightmap_scale_bias: [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?, cur.read_f64()?],
        weightmap_scale_bias: [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?, cur.read_f64()?],
    })
}

fn read_scene_lighting(cur: &mut Cursor<'_>) -> Result<LiveSceneLightingPod, SnapshotError> {
    Ok(LiveSceneLightingPod {
        present_flags: cur.read_u32()?,
        sun_atmosphere_index: cur.read_i32()?,
        sun_dir: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        sun_intensity: cur.read_f32()?,
        sun_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        sun_source_angle_deg: cur.read_f32()?,
        sky_intensity: cur.read_f32()?,
        sky_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        sky_lower_hemisphere_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        atmosphere_bottom_radius_km: cur.read_f32()?,
        atmosphere_height_km: cur.read_f32()?,
        rayleigh_scattering_scale: cur.read_f32()?,
        mie_scattering_scale: cur.read_f32()?,
        mie_anisotropy: cur.read_f32()?,
        sky_luminance_factor: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        aerial_perspective_scale: cur.read_f32()?,
        fog_density: cur.read_f32()?,
        fog_height_falloff: cur.read_f32()?,
        fog_max_opacity: cur.read_f32()?,
        fog_start_distance: cur.read_f32()?,
        fog_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        volumetric_fog_enabled: cur.read_u32()?,
        cloud_bottom_km: cur.read_f32()?,
        cloud_height_km: cur.read_f32()?,
        cloud_tracing_max_dist_km: cur.read_f32()?,
        cloud_planet_radius_km: cur.read_f32()?,
        exposure_ev100: cur.read_f32()?,
        exposure_min_brightness: cur.read_f32()?,
        exposure_max_brightness: cur.read_f32()?,
        post_process_priority: cur.read_f32()?,
        water_level_z: cur.read_f32()?,
        bloom_intensity: cur.read_f32()?,
        film_slope: cur.read_f32()?,
        _pad: [0; 3],
    })
}

fn read_material(cur: &mut Cursor<'_>) -> Result<AseMaterialPbrPod, SnapshotError> {
    Ok(AseMaterialPbrPod {
        material_ptr: cur.read_u64()?,
        parent_material_ptr: cur.read_u64()?,
        root_material_ptr: cur.read_u64()?,
        albedo_texture_ptr: cur.read_u64()?,
        normal_texture_ptr: cur.read_u64()?,
        orm_texture_ptr: cur.read_u64()?,
        emissive_texture_ptr: cur.read_u64()?,
        subsurface_texture_ptr: cur.read_u64()?,
        base_color_tint: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        emissive_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        subsurface_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        roughness_scalar: cur.read_f32()?,
        metallic_scalar: cur.read_f32()?,
        emissive_intensity: cur.read_f32()?,
        normal_strength: cur.read_f32()?,
        opacity_mask_clip_value: cur.read_f32()?,
        material_domain: cur.read_u8()?,
        blend_mode: cur.read_u8()?,
        shading_model: cur.read_u8()?,
        two_sided: cur.read_u8()?,
        scalar_param_count: cur.read_u32()?,
        vector_param_count: cur.read_u32()?,
        texture_param_count: cur.read_u32()?,
        param_flags: cur.read_u32()?,
    })
}

fn read_texture_mip(cur: &mut Cursor<'_>) -> Result<AseTextureMipPod, SnapshotError> {
    Ok(AseTextureMipPod {
        texture_ptr: cur.read_u64()?,
        mip_bulk_data_ptr: cur.read_u64()?,
        byte_offset: cur.read_u64()?,
        byte_len: cur.read_u32()?,
        size_x: cur.read_u32()?,
        size_y: cur.read_u32()?,
        mip_size_x: cur.read_u32()?,
        mip_size_y: cur.read_u32()?,
        pixel_format: cur.read_u32()?,
        mip_index: cur.read_u32()?,
        mip_count: cur.read_u32()?,
        resident_mips: cur.read_u32()?,
        bulk_data_flags: cur.read_u32()?,
        srgb: cur.read_u8()?,
        compression_settings: cur.read_u8()?,
        filter: cur.read_u8()?,
        lod_group: cur.read_u8()?,
        _pad: 0,
    })
}

fn read_landscape_surface(cur: &mut Cursor<'_>) -> Result<AseLandscapeSurfacePod, SnapshotError> {
    let component_ptr = cur.read_u64()?;
    let proxy_ptr = cur.read_u64()?;
    let material_ptr = cur.read_u64()?;
    let heightmap_texture_ptr = cur.read_u64()?;
    let xy_offsetmap_texture_ptr = cur.read_u64()?;
    let section_base_x = cur.read_i32()?;
    let section_base_y = cur.read_i32()?;
    let component_size_quads = cur.read_i32()?;
    let subsection_size_quads = cur.read_i32()?;
    let num_subsections = cur.read_i32()?;
    let forced_lod = cur.read_i32()?;
    let weightmap_subsection_offset = cur.read_f32()?;
    let layer_offset = cur.read_u32()?;
    let layer_count = cur.read_u32()?;
    let weightmap_texture_count = cur.read_u32()?;
    let mut weightmap_texture_ptrs = [0u64; 8];
    for slot in &mut weightmap_texture_ptrs {
        *slot = cur.read_u64()?;
    }
    let heightmap_scale_bias = [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?, cur.read_f64()?];
    let weightmap_scale_bias = [cur.read_f64()?, cur.read_f64()?, cur.read_f64()?, cur.read_f64()?];
    Ok(AseLandscapeSurfacePod {
        component_ptr,
        proxy_ptr,
        material_ptr,
        heightmap_texture_ptr,
        xy_offsetmap_texture_ptr,
        section_base_x,
        section_base_y,
        component_size_quads,
        subsection_size_quads,
        num_subsections,
        forced_lod,
        weightmap_subsection_offset,
        layer_offset,
        layer_count,
        weightmap_texture_count,
        weightmap_texture_ptrs,
        heightmap_scale_bias,
        weightmap_scale_bias,
    })
}

fn read_landscape_layer(cur: &mut Cursor<'_>) -> Result<AseLandscapeLayerPod, SnapshotError> {
    Ok(AseLandscapeLayerPod {
        layer_info_ptr: cur.read_u64()?,
        weightmap_texture_ptr: cur.read_u64()?,
        layer_name_hash: cur.read_u64()?,
        debug_color: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        hardness: cur.read_f32()?,
        texture_index: cur.read_u8()?,
        texture_channel: cur.read_u8()?,
        no_weight_blend: cur.read_u8()?,
        _pad: 0,
    })
}

fn read_skeletal_skin(cur: &mut Cursor<'_>) -> Result<AseSkeletalSkinningPod, SnapshotError> {
    Ok(AseSkeletalSkinningPod {
        component_ptr: cur.read_u64()?,
        skeletal_mesh_ptr: cur.read_u64()?,
        master_pose_component_ptr: cur.read_u64()?,
        bone_matrix_offset: cur.read_u32()?,
        bone_matrix_count: cur.read_u32()?,
        source_kind: cur.read_u8()?,
        has_inv_bind_matrices: cur.read_u8()?,
        visible: cur.read_u8()?,
        hidden_in_game: cur.read_u8()?,
        _pad: 0,
    })
}

fn read_bone_matrix(cur: &mut Cursor<'_>) -> Result<AseBoneMatrixPod, SnapshotError> {
    let mut rows = [[0.0f32; 4]; 3];
    for row in &mut rows {
        for slot in row.iter_mut() {
            *slot = cur.read_f32()?;
        }
    }
    Ok(AseBoneMatrixPod { rows })
}

fn read_skeletal_lod0(cur: &mut Cursor<'_>) -> Result<AseSkeletalLod0Pod, SnapshotError> {
    Ok(AseSkeletalLod0Pod {
        skeletal_mesh_ptr: cur.read_u64()?,
        resource_ptr: cur.read_u64()?,
        lod0_ptr: cur.read_u64()?,
        vertex_data_ptr: cur.read_u64()?,
        index_data_ptr: cur.read_u64()?,
        vertex_stride: cur.read_u32()?,
        num_vertices: cur.read_u32()?,
        num_tex_coords: cur.read_u32()?,
        index_count: cur.read_u32()?,
        index_stride: cur.read_u32()?,
        section_count: cur.read_u32()?,
        chunk_count: cur.read_u32()?,
        ref_bone_count: cur.read_u32()?,
        inv_bind_count: cur.read_u32()?,
        material_count: cur.read_u32()?,
        active_bone_count: cur.read_u32()?,
        max_bone_influences: cur.read_u32()?,
        extra_bone_influences: cur.read_u8()?,
        full_precision_uvs: cur.read_u8()?,
        needs_cpu_access: cur.read_u8()?,
        _pad: 0,
        mesh_origin: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        mesh_extension: [cur.read_f32()?, cur.read_f32()?, cur.read_f32()?],
        _pad2: 0,
    })
}

fn write_frame_receipt(out: &mut Vec<u8>, r: &AseFrameReceipt) {
    write_u64(out, r.frame_index);
    write_u32(out, r.present_mode as u32);
    write_u64(out, r.backbuffer.resource_ptr);
    write_u64(out, r.backbuffer.generation);
    write_u64(out, r.backbuffer.resize_epoch);
    write_u32(out, r.backbuffer.width);
    write_u32(out, r.backbuffer.height);
    write_u32(out, r.backbuffer.dxgi_format);
    write_u32(out, r.backbuffer.sample_count);
    write_u32(out, r.vulkan_status as u32);
    write_u8(out, u8::from(r.native_ue4_3d_skipped));
    write_u8(out, u8::from(r.copy_before_slate_executed));
    write_u8(out, u8::from(r.keyed_mutex_synced));
    write_i32(out, r.present_outcome.to_cabi_code());
    write_i32(out, r.present_hresult);
    write_u32(out, r.fallback_reason as u32);
}

fn read_frame_receipt(cur: &mut Cursor<'_>) -> Result<AseFrameReceipt, SnapshotError> {
    let frame_index = cur.read_u64()?;
    let present_mode = AsePresentMode::from_u32(cur.read_u32()?).unwrap_or(AsePresentMode::ObserverOnly);
    let backbuffer = AcquiredBackbufferIdentity {
        resource_ptr: cur.read_u64()?,
        generation: cur.read_u64()?,
        resize_epoch: cur.read_u64()?,
        width: cur.read_u32()?,
        height: cur.read_u32()?,
        dxgi_format: cur.read_u32()?,
        sample_count: cur.read_u32()?,
    };
    let vulkan_status =
        VulkanCompletionStatus::from_u32(cur.read_u32()?).unwrap_or(VulkanCompletionStatus::NotSubmitted);
    let native_ue4_3d_skipped = cur.read_u8()? != 0;
    let copy_before_slate_executed = cur.read_u8()? != 0;
    let keyed_mutex_synced = cur.read_u8()? != 0;
    let present_outcome = match cur.read_i32()? {
        0 => PresentOutcome::Ok,
        -1 => PresentOutcome::ImportFailed,
        -3 => PresentOutcome::DeviceRemoved,
        _ => PresentOutcome::HostRenderError,
    };
    let present_hresult = cur.read_i32()?;
    let fallback_reason = FallbackReason::from_u32(cur.read_u32()?);
    Ok(AseFrameReceipt {
        frame_index,
        present_mode,
        backbuffer,
        vulkan_status,
        native_ue4_3d_skipped,
        copy_before_slate_executed,
        keyed_mutex_synced,
        present_outcome,
        present_hresult,
        fallback_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> CapturedWorldSnapshot {
        let mut proj = [0.0f64; 16];
        proj[0] = 1.25;
        proj[5] = 2.22;
        proj[11] = 1.0;
        let mut view = [0.0f64; 16];
        view[0] = 1.0;
        view[5] = 1.0;
        view[10] = 1.0;
        view[15] = 1.0;
        CapturedWorldSnapshot {
            engine_flavor: ASE_ENGINE_FLAVOR,
            world: WorldSnapshotHeader {
                world_ptr: 0x1000_1000,
                persistent_level_ptr: 0x1000_2000,
                levels_data_ptr: 0x1000_3000,
                level_count: 3,
                _pad0: 0,
                scene_ptr: 0x1000_4000,
                physics_scene_ptr: 0x1000_5000,
                net_driver_ptr: 0x1000_6000,
                time_seconds: 1234.567,
            },
            camera: CameraSnapshot {
                origin: [1024.0, -2048.5, 512.25],
                projection: proj,
                view,
            },
            exe_base: 0x0000_7FF6_1000_0000,
            water_level_z: -145.0,
            has_water_level: true,
            scene_lighting: LiveSceneLightingPod {
                present_flags: super::super::abi::SCENE_LIGHTING_HAS_SUN
                    | super::super::abi::SCENE_LIGHTING_HAS_SKY_LIGHT
                    | super::super::abi::SCENE_LIGHTING_HAS_HEIGHT_FOG
                    | SCENE_LIGHTING_HAS_WATER_LEVEL,
                sun_dir: [0.4, -0.5, 0.768],
                sun_intensity: 4.5,
                sun_color: [1.0, 0.94, 0.85],
                sun_source_angle_deg: 0.5357,
                sky_intensity: 1.2,
                sky_color: [0.65, 0.8, 1.0],
                fog_density: 0.02,
                fog_height_falloff: 0.2,
                fog_max_opacity: 0.95,
                fog_start_distance: 150.0,
                fog_color: [0.45, 0.64, 0.95],
                water_level_z: -145.0,
                ..Default::default()
            },
            statics: vec![StaticMeshInstancePod {
                component_ptr: 0x2000_0100,
                static_mesh_ptr: 0x3000_0100,
                transform: TransformPod::from_ue45_f32([0.0, 0.0, 0.0, 1.0], [10.0, 20.0, 30.0], [1.0, 1.0, 1.0]),
                bounds_scale: 1.5,
                visibility_id: 42,
                visible: 1,
                hidden_in_game: 0,
                _pad: [0; 6],
            }],
            ism: vec![InstancedStaticMeshBatchPod {
                component_ptr: 0x2000_0200,
                static_mesh_ptr: 0x3000_0200,
                transform: TransformPod::from_ue45_f32([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
                instance_data_ptr: 0x4000_0200,
                instance_count: 256,
                custom_data_floats: 0,
                custom_data_ptr: 0,
                custom_data_len: 0,
                visible: 1,
                hidden_in_game: 0,
                _pad: [0; 2],
            }],
            skeletal: vec![SkeletalMeshPod {
                component_ptr: 0x2000_0300,
                skinned_asset_ptr: 0x3000_0300,
                anim_instance_ptr: 0x3000_0380,
                transform: TransformPod::from_ue45_f32([0.0, 0.0, 0.707, 0.707], [500.0, 600.0, 100.0], [2.0, 2.0, 2.0]),
                bone_buffer_ptr: 0x4000_0300,
                bone_count: 72,
                read_buffer_index: 0,
                global_anim_rate_scale: 1.25,
                vis_based_anim_tick_opt: 1,
                visible: 1,
                hidden_in_game: 0,
                _pad: 0,
            }],
            lights: vec![LightPod {
                component_ptr: 0x2000_0400,
                transform: TransformPod::from_ue45_f32([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 9999.0], [1.0, 1.0, 1.0]),
                intensity: 3.14,
                color_bgra: [200, 230, 255, 255],
                color_linear: [1.0, 0.79, 0.58, 1.0],
                temperature: 6500.0,
                attenuation_radius: 1500.0,
                inner_cone_angle: 15.0,
                outer_cone_angle: 30.0,
                light_source_angle: 0.53,
                cast_shadows: 1,
                use_temperature: 0,
                visible: 1,
                _pad: 0,
            }],
            landscapes: vec![LandscapeTilePod {
                component_ptr: 0x2000_0500,
                heightmap_texture_ptr: 0x3000_0500,
                transform: TransformPod::from_ue45_f32([0.0, 0.0, 0.0, 1.0], [-80000.0, -80000.0, 0.0], [100.0, 100.0, 100.0]),
                section_base_x: 126,
                section_base_y: 252,
                component_size_quads: 126,
                subsection_size_quads: 63,
                num_subsections: 2,
                _pad0: 0,
                heightmap_scale_bias: [0.25, 0.25, 0.5, 0.0],
                weightmap_scale_bias: [0.5, 0.5, 0.0, 0.25],
            }],
            materials: vec![AseMaterialPbrPod {
                material_ptr: 0x5000_0100,
                parent_material_ptr: 0x5000_0000,
                root_material_ptr: 0x5000_0000,
                albedo_texture_ptr: 0x6000_0100,
                normal_texture_ptr: 0x6000_0200,
                base_color_tint: [0.85, 0.9, 0.75, 1.0],
                roughness_scalar: 0.42,
                metallic_scalar: 0.1,
                blend_mode: 1,
                two_sided: 1,
                scalar_param_count: 2,
                vector_param_count: 1,
                texture_param_count: 2,
                param_flags: super::super::abi::ASE_MAT_IS_INSTANCE
                    | super::super::abi::ASE_MAT_HAS_BASE_COLOR_TINT
                    | super::super::abi::ASE_MAT_HAS_ROUGHNESS_SCALAR,
                ..Default::default()
            }],
            textures: vec![AseTextureMipPod {
                texture_ptr: 0x6000_0100,
                mip_bulk_data_ptr: 0x7000_0100,
                byte_offset: 0,
                byte_len: 16,
                size_x: 512,
                size_y: 512,
                mip_size_x: 8,
                mip_size_y: 8,
                pixel_format: 5,
                mip_index: 6,
                mip_count: 10,
                resident_mips: 4,
                bulk_data_flags: 0x20,
                srgb: 1,
                compression_settings: 0,
                filter: 2,
                lod_group: 0,
                _pad: 0,
            }],
            texture_bytes: (0u8..16u8).collect(),
            landscape_surfaces: vec![AseLandscapeSurfacePod {
                component_ptr: 0x2000_0500,
                proxy_ptr: 0x2000_04F0,
                material_ptr: 0x5000_0100,
                heightmap_texture_ptr: 0x3000_0500,
                xy_offsetmap_texture_ptr: 0,
                section_base_x: 126,
                section_base_y: 252,
                component_size_quads: 126,
                subsection_size_quads: 63,
                num_subsections: 2,
                forced_lod: -1,
                weightmap_subsection_offset: 0.5,
                layer_offset: 0,
                layer_count: 1,
                weightmap_texture_count: 1,
                weightmap_texture_ptrs: [0x6000_0300, 0, 0, 0, 0, 0, 0, 0],
                heightmap_scale_bias: [0.25, 0.25, 0.5, 0.0],
                weightmap_scale_bias: [0.5, 0.5, 0.0, 0.25],
            }],
            landscape_layers: vec![AseLandscapeLayerPod {
                layer_info_ptr: 0x6000_0400,
                weightmap_texture_ptr: 0x6000_0300,
                layer_name_hash: 0xDEAD_BEEF_CAFE_BABE,
                debug_color: [0.2, 0.7, 0.3, 1.0],
                hardness: 0.65,
                texture_index: 0,
                texture_channel: 2,
                no_weight_blend: 0,
                _pad: 0,
            }],
            skeletal_skins: vec![AseSkeletalSkinningPod {
                component_ptr: 0x2000_0300,
                skeletal_mesh_ptr: 0x3000_0300,
                master_pose_component_ptr: 0,
                bone_matrix_offset: 0,
                bone_matrix_count: 2,
                source_kind: super::super::abi::ASE_SKEL_BONE_SRC_SPACE_BASES,
                has_inv_bind_matrices: 1,
                visible: 1,
                hidden_in_game: 0,
                _pad: 0,
            }],
            skeletal_bones: vec![
                AseBoneMatrixPod::IDENTITY,
                AseBoneMatrixPod {
                    rows: [
                        [1.0, 0.0, 0.0, 12.5],
                        [0.0, 1.0, 0.0, -4.25],
                        [0.0, 0.0, 1.0, 8.0],
                    ],
                },
            ],
            skeletal_lods: vec![AseSkeletalLod0Pod {
                skeletal_mesh_ptr: 0x3000_0300,
                resource_ptr: 0x3000_0400,
                lod0_ptr: 0x3000_0500,
                vertex_data_ptr: 0x3000_0600,
                index_data_ptr: 0x3000_0700,
                vertex_stride: 32,
                num_vertices: 4096,
                num_tex_coords: 1,
                index_count: 18_000,
                index_stride: 2,
                section_count: 2,
                chunk_count: 1,
                ref_bone_count: 72,
                inv_bind_count: 72,
                material_count: 2,
                active_bone_count: 68,
                max_bone_influences: 4,
                extra_bone_influences: 0,
                full_precision_uvs: 0,
                needs_cpu_access: 1,
                _pad: 0,
                mesh_origin: [0.0, 0.0, 50.0],
                mesh_extension: [120.0, 120.0, 120.0],
                _pad2: 0,
            }],
            present_mode: AsePresentMode::ObserverOnly,
            frame_receipt: None,
        }
    }

    #[test]
    fn snapshot_env_gating_defaults_off() {
        assert_eq!(snapshot_out_path_from(None), None);
        assert_eq!(snapshot_out_path_from(Some("")), None);
        assert_eq!(snapshot_out_path_from(Some("   ")), None);
        assert_eq!(
            snapshot_out_path_from(Some("  C:\\temp\\ase_world.arkw  ")),
            Some(PathBuf::from(r"C:\temp\ase_world.arkw"))
        );
    }

    #[test]
    fn snapshot_binary_roundtrip_is_byte_exact_and_replays_into_submission() {
        let orig = sample_snapshot();
        let bytes = orig.to_bytes();
        let decoded = CapturedWorldSnapshot::from_bytes(&bytes).expect("decode");
        assert_eq!(decoded, orig);
        // Re-encoding produces byte-for-byte identical output.
        assert_eq!(decoded.to_bytes(), bytes);

        let sub = decoded.as_submission();
        assert_eq!(sub.abi_version, HOST_ABI_VERSION);
        assert_eq!(sub.world, orig.world);
        assert_eq!(sub.camera, orig.camera);
        assert_eq!(sub.statics.len, 1);
        assert_eq!(sub.ism.len, 1);
        assert_eq!(sub.skeletal.len, 1);
        assert_eq!(sub.lights.len, 1);
        assert_eq!(sub.landscapes.len, 1);
        assert_eq!(sub.has_water_level, 1);
        assert_eq!(sub.water_level_z, -145.0);
        assert_eq!(sub.scene_lighting, orig.scene_lighting);

        let parity = decoded.as_parity_submission();
        assert_eq!(parity.base.abi_version, HOST_ABI_VERSION);
        assert_eq!(parity.parity_magic, ASE_PARITY_MAGIC);
        assert_eq!(parity.parity_version, ASE_PARITY_VERSION);
        assert_eq!(parity.materials.len, 1);
        assert_eq!(parity.textures.len, 1);
        assert_eq!(parity.texture_bytes.len, 16);
        assert_eq!(parity.landscape_surfaces.len, 1);
        assert_eq!(parity.landscape_layers.len, 1);
        assert_eq!(parity.skeletal_skins.len, 1);
        assert_eq!(parity.skeletal_bones.len, 2);
        assert_eq!(parity.skeletal_lods.len, 1);
    }

    #[test]
    fn snapshot_file_write_read_roundtrip_and_corruption_rejection() {
        let orig = sample_snapshot();
        let mut path = std::env::temp_dir();
        path.push(format!("ase_world_snap_test_{}.arkw", std::process::id()));

        let written = orig.write_to_path(&path).expect("write snapshot");
        assert!(written > HEADER_PREFIX_LEN);
        let reloaded = CapturedWorldSnapshot::read_from_path(&path).expect("read snapshot");
        assert_eq!(reloaded, orig);
        let _ = std::fs::remove_file(&path);

        // Corruption rejection cases:
        let bytes = orig.to_bytes();
        assert!(matches!(CapturedWorldSnapshot::from_bytes(&bytes[..10]), Err(SnapshotError::Truncated)));

        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(matches!(CapturedWorldSnapshot::from_bytes(&bad_magic), Err(SnapshotError::BadMagic(_))));

        let mut bad_ver = bytes.clone();
        bad_ver[4..8].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(CapturedWorldSnapshot::from_bytes(&bad_ver), Err(SnapshotError::UnsupportedVersion(99))));

        let mut flipped = bytes.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        assert!(matches!(
            CapturedWorldSnapshot::from_bytes(&flipped),
            Err(SnapshotError::ChecksumMismatch { .. })
        ));

        // Truncated payload with recomputed valid checksum must still return Truncated.
        let truncated_payload = &bytes[HEADER_PREFIX_LEN..HEADER_PREFIX_LEN + 16];
        let mut trunc_valid_crc = Vec::new();
        trunc_valid_crc.extend_from_slice(&SNAPSHOT_MAGIC);
        write_u32(&mut trunc_valid_crc, SNAPSHOT_VERSION);
        write_u32(&mut trunc_valid_crc, ASE_ENGINE_FLAVOR);
        write_u32(&mut trunc_valid_crc, 0);
        write_u64(&mut trunc_valid_crc, fnv1a_64(truncated_payload));
        trunc_valid_crc.extend_from_slice(truncated_payload);
        assert!(matches!(
            CapturedWorldSnapshot::from_bytes(&trunc_valid_crc),
            Err(SnapshotError::Truncated)
        ));
    }

    #[test]
    fn snapshot_capture_latch_dumps_once_and_stems_repeat_writes() {
        // Default-off latch never writes.
        let mut off_latch = SnapshotCaptureLatch::new(None);
        assert!(!off_latch.is_pending());
        let cache = AseLiveSceneCache::default();
        assert!(off_latch
            .maybe_capture(&cache, WorldSnapshotHeader::default(), CameraSnapshot::default(), 0, None)
            .is_none());

        let mut path = std::env::temp_dir();
        path.push(format!("ase_latch_test_{}.arkw", std::process::id()));
        let mut latch = SnapshotCaptureLatch::new(Some(path.clone()));
        latch.fallback_after_frames = 2;
        assert!(latch.is_pending());

        // Frame 1: discovery incomplete and < fallback -> no dump yet.
        assert!(latch
            .maybe_capture(&cache, WorldSnapshotHeader::default(), CameraSnapshot::default(), 0x1000, None)
            .is_none());
        assert!(latch.is_pending());

        // Frame 2: hits fallback threshold -> dumps once and disarms.
        let res = latch
            .maybe_capture(&cache, WorldSnapshotHeader::default(), CameraSnapshot::default(), 0x1000, Some(-100.0))
            .expect("should capture on frame 2")
            .expect("write ok");
        assert_eq!(res.0, path);
        assert!(res.1 > HEADER_PREFIX_LEN);
        assert!(latch.has_captured());
        assert!(!latch.is_pending());

        // Frame 3: already captured -> returns None without touching disk.
        assert!(latch
            .maybe_capture(&cache, WorldSnapshotHeader::default(), CameraSnapshot::default(), 0x1000, None)
            .is_none());

        let loaded = CapturedWorldSnapshot::read_from_path(&path).expect("re-read latch output");
        assert_eq!(loaded.exe_base, 0x1000);
        assert!(loaded.has_water_level);
        assert_eq!(loaded.water_level_z, -100.0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn snapshot_capture_live_upgrades_from_empty_transition_to_populated_world() {
        let mut path = std::env::temp_dir();
        path.push(format!("ase_latch_live_test_{}.arkw", std::process::id()));
        let mut latch = SnapshotCaptureLatch::new(Some(path.clone()));
        latch.fallback_after_frames = 1;

        let mut cache = AseLiveSceneCache::default();
        let entry_world = WorldSnapshotHeader { world_ptr: 0x100, ..Default::default() };
        let res1 = latch
            .maybe_capture_live(&cache, entry_world, CameraSnapshot::default(), 0x1000, None)
            .expect("captures initial world")
            .expect("write ok");
        assert!(res1.1 > HEADER_PREFIX_LEN);

        // Same entity count -> no rewrite.
        assert!(latch
            .maybe_capture_live(&cache, entry_world, CameraSnapshot::default(), 0x1000, None)
            .is_none());

        // Populate cache + simulate discovery complete via new world.
        cache.statics.push(StaticMeshInstancePod::default());
        cache.lights.push(LightPod::default());
        // With fallback_after_frames=1 and no active levels, discovery_complete is false, so
        // maybe_capture_live only upgrades once discovery_complete is true (no partial-scan churn).
        assert!(latch
            .maybe_capture_live(&cache, WorldSnapshotHeader { world_ptr: 0x200, ..Default::default() }, CameraSnapshot::default(), 0x1000, None)
            .is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn snapshot_v2_remains_readable_and_oob_texture_slice_is_rejected() {
        let mut orig = sample_snapshot();
        orig.materials.clear();
        orig.textures.clear();
        orig.texture_bytes.clear();
        orig.landscape_surfaces.clear();
        orig.landscape_layers.clear();
        orig.skeletal_skins.clear();
        orig.skeletal_bones.clear();
        orig.skeletal_lods.clear();

        // Build a canonical v2 payload (stops right after LiveSceneLightingPod).
        let v4_bytes = orig.to_bytes();
        // v3 appends 8 u32 zero counts (32 bytes) and v4 appends present_mode (4 B) + has_receipt=0 (1 B).
        let v2_payload = &v4_bytes[HEADER_PREFIX_LEN..v4_bytes.len() - 37];
        let mut v2_bytes = Vec::with_capacity(HEADER_PREFIX_LEN + v2_payload.len());
        v2_bytes.extend_from_slice(&SNAPSHOT_MAGIC);
        write_u32(&mut v2_bytes, 2);
        write_u32(&mut v2_bytes, ASE_ENGINE_FLAVOR);
        write_u32(&mut v2_bytes, 0);
        write_u64(&mut v2_bytes, fnv1a_64(v2_payload));
        v2_bytes.extend_from_slice(v2_payload);

        let decoded_v2 = CapturedWorldSnapshot::from_bytes(&v2_bytes).expect("v2 backwards-compat decode");
        assert_eq!(decoded_v2, orig);
        assert_eq!(decoded_v2.present_mode, AsePresentMode::ObserverOnly);
        assert_eq!(decoded_v2.frame_receipt, None);

        // Out-of-bounds texture_bytes slice must fail closed with Truncated.
        let mut bad = sample_snapshot();
        bad.textures[0].byte_offset = 100;
        bad.textures[0].byte_len = 64;
        let bad_bytes = bad.to_bytes();
        assert!(matches!(
            CapturedWorldSnapshot::from_bytes(&bad_bytes),
            Err(SnapshotError::Truncated)
        ));
    }

    #[test]
    fn snapshot_v4_preserves_explicit_present_mode_and_frame_receipt() {
        let mut snap = sample_snapshot();
        assert_eq!(snap.present_mode, AsePresentMode::ObserverOnly);

        let receipt = AseFrameReceipt {
            frame_index: 42,
            present_mode: AsePresentMode::DirectD3d11BeforeSlate,
            backbuffer: AcquiredBackbufferIdentity {
                resource_ptr: 0xDEAD_BEEF_1000,
                generation: 3,
                resize_epoch: 2,
                width: 2560,
                height: 1440,
                dxgi_format: super::super::abi::dxgi_format::B8G8R8A8_UNORM,
                sample_count: 1,
            },
            vulkan_status: VulkanCompletionStatus::Completed,
            native_ue4_3d_skipped: true,
            copy_before_slate_executed: true,
            keyed_mutex_synced: true,
            present_outcome: PresentOutcome::Ok,
            present_hresult: 0,
            fallback_reason: FallbackReason::None,
        };
        assert!(receipt.is_verified_cutover());
        snap.present_mode = AsePresentMode::DirectD3d11BeforeSlate;
        snap.frame_receipt = Some(receipt);

        let bytes = snap.to_bytes();
        let decoded = CapturedWorldSnapshot::from_bytes(&bytes).expect("decode v4 with receipt");
        assert_eq!(decoded.present_mode, AsePresentMode::DirectD3d11BeforeSlate);
        assert_eq!(decoded.frame_receipt, Some(receipt));
        assert!(decoded.frame_receipt.unwrap().is_verified_cutover());

        // Also verify FailedClosed snapshot roundtrip.
        snap.present_mode = AsePresentMode::FailedClosed;
        snap.frame_receipt = Some(AseFrameReceipt {
            present_mode: AsePresentMode::FailedClosed,
            vulkan_status: VulkanCompletionStatus::CapabilityMismatch,
            native_ue4_3d_skipped: false,
            copy_before_slate_executed: false,
            keyed_mutex_synced: false,
            present_outcome: PresentOutcome::HostRenderError,
            fallback_reason: FallbackReason::AbiMismatch,
            ..receipt
        });
        let fc_decoded = CapturedWorldSnapshot::from_bytes(&snap.to_bytes()).expect("decode failed closed");
        assert_eq!(fc_decoded.present_mode, AsePresentMode::FailedClosed);
        assert!(!fc_decoded.frame_receipt.unwrap().is_verified_cutover());
    }
}
