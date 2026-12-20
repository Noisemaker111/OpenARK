//! On-demand resolver for placed structure [`BodyGeometry`] and component actor-local transforms
//! from cooked UE 4.5 / ARK packages.
//!
//! Supports both standalone cooked `.uasset` files under `ShooterGame/Content` (e.g. Linux
//! dedicated servers and mods) and SeekFree cooked bundles under
//! `ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/` (`primalgamedata_bp.uasset`,
//! `meshbundle.uasset`, `base_extraresourcescontainer_*.uasset`).
//!
//! Uses bounded file reads: only each package's header (`[0..TotalHeaderSize)`) and the exact
//! export / bulk-data byte ranges for the requested structure are read from disk, avoiding
//! multi-gigabyte reads of cooked bundles.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use ark_package::props::RF_CLASS_DEFAULT_OBJECT;
use ark_package::summary::Summary;
use ark_package::{Export, Package, PackageIndex};
use ue_archive::Reader;

use crate::channel::CollisionFilter;
use crate::geometry::BodyGeometry;
use crate::math::{Aabb, Transform, Vec3};
use crate::package::{
    body_instance_is_explicit, decode_body_setup_from_export, find_object_prop, find_prop, find_rotator_prop,
    find_struct_prop,
    parse_body_instance_filter, parse_component_transform,
};

/// One resolved collision mesh component of a placed structure Blueprint.
#[derive(Clone, Debug)]
pub struct ResolvedStructureComponent {
    /// Component export name on the CDO (e.g. `"StructureMesh"`).
    pub component_name: String,
    /// Full UE4 `StaticMesh` asset path (e.g. `"/Game/PrimalEarth/Structures/Stone/Stone_Floor/SM_Stone_Floor.SM_Stone_Floor"`).
    pub mesh_path: String,
    /// Component transform in actor-local space, built from `RelativeLocation` / `RelativeRotation`
    /// / `RelativeScale3D` (composed along any intermediate `AttachParent` chain up to
    /// `RootComponent`, never using stale cooked `ComponentToWorld`).
    pub local_transform: Transform,
    /// This component is the CDO's `RootComponent`, so `local_transform` is its own
    /// relative transform rather than one composed under [`ResolvedStructure::root_scale`].
    pub is_root: bool,
    /// ARK `UActorComponent::CustomTag` (`None` when unset), which
    /// `APrimalStructure::SetStructureCollisionChannels` compares against.
    pub custom_tag: Option<String>,
    /// The component's own `Relative*` transform.
    pub relative_transform: Transform,
    /// `AttachParent` chain nearest first, up to but excluding `RootComponent`.
    /// `local_transform` is `relative_transform` composed under each in turn.
    pub parents: Vec<ResolvedAttachParent>,
    /// Effective collision filter (component `BodyInstance` when explicit, else `UBodySetup::DefaultInstance`).
    pub filter: CollisionFilter,
    /// Decoded `UBodySetup` collision geometry in mesh-local space (before `local_transform`).
    pub geometry: BodyGeometry,
}

impl ResolvedStructureComponent {
    /// Actor-local AABB of this component after applying `local_transform`.
    #[inline]
    pub fn local_bounds(&self) -> Aabb {
        self.geometry.local_bounds.transformed(self.local_transform)
    }

    /// World-space transform for placing this component into [`crate::StaticScene`] given the
    /// owning structure actor's world transform.
    #[inline]
    pub fn world_transform(&self, actor_transform: Transform) -> Transform {
        self.local_transform.compose(actor_transform)
    }
}

/// One scene component between a mesh and the `RootComponent`.
#[derive(Clone, Debug)]
pub struct ResolvedAttachParent {
    /// Component export name on the CDO (e.g. `"DoorRoot"`).
    pub component_name: String,
    /// Template `Relative*` transform.
    pub transform: Transform,
    /// Template `RelativeRotation` as `FRotator` degrees `[pitch, yaw, roll]`
    /// (`None` when cooked as a quaternion).
    pub rotator: Option<[f32; 3]>,
}

/// Resolved collision components for one placed structure Blueprint class.
#[derive(Clone, Debug)]
pub struct ResolvedStructure {
    /// Normalized Blueprint class name (e.g. `"Floor_Stone_C"`).
    pub class_name: String,
    /// Colliding `StaticMeshComponent`s on the class default object (`MyStaticMesh` first when present).
    pub components: Vec<ResolvedStructureComponent>,
    /// Template `RelativeScale3D` of the CDO's `RootComponent` (`USceneComponent` default
    /// `(1, 1, 1)`); every non-root `local_transform` sits under it.
    pub root_scale: Vec3,
    /// `AttachParent` of the CDO's `MyStaticMesh`: `Some(None)` when that is the
    /// `RootComponent`, `None` without a `MyStaticMesh`.
    pub my_static_mesh_parent: Option<Option<String>>,
    /// `AttachParent` of the CDO-owned `StaticMeshComponent` named `SecondDoor`, as above.
    pub second_door_parent: Option<Option<String>>,
}

impl ResolvedStructure {
    /// Primary structure mesh component (typically `StructureMesh`).
    #[inline]
    pub fn primary(&self) -> Option<&ResolvedStructureComponent> {
        self.components.first()
    }

    /// Combined actor-local AABB across all resolved components.
    pub fn local_bounds(&self) -> Aabb {
        let mut bounds = Aabb::EMPTY;
        for c in &self.components {
            bounds.grow_aabb(c.local_bounds());
        }
        bounds
    }
}

/// Cached `(BodyGeometry, default_filter)` decoded from a `StaticMesh`'s `UBodySetup`.
#[derive(Clone, Debug)]
struct CachedMeshBody {
    geometry: BodyGeometry,
    default_filter: CollisionFilter,
}

/// Opened `.uasset` package whose header (`[0..TotalHeaderSize)`) is parsed in memory while
/// export serial data and external `FByteBulkData` payloads are read on demand via bounded seeks.
struct BoundedPackage {
    path: PathBuf,
    file: File,
    file_len: u64,
    pkg: Package,
    /// Lowercase CDO export name (`default__floor_stone_c`) -> 1-based export index.
    cdo_by_name: HashMap<String, usize>,
    /// Lowercase `(package_path, object_name)` -> 1-based `StaticMesh` export index.
    mesh_by_full_path: HashMap<(String, String), usize>,
    /// Lowercase `object_name` -> 1-based `StaticMesh` export index (for standalone packages or
    /// callers without a package path).
    mesh_by_short_name: HashMap<String, usize>,
    /// Owning `StaticMesh` 1-based export index -> 1-based `BodySetup` export index.
    body_setup_by_outer: HashMap<PackageIndex, usize>,
}

impl BoundedPackage {
    fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("stat {}: {e}", path.display()))?
            .len();
        if file_len < 64 {
            return Err(format!("{} too small ({file_len} bytes)", path.display()));
        }

        let mut probe_len = (64 * 1024usize).min(file_len as usize);
        let mut buf = vec![0u8; probe_len];
        file.read_exact(&mut buf)
            .map_err(|e| format!("read summary {}: {e}", path.display()))?;

        let summary = loop {
            let mut r = Reader::new(&buf);
            match Summary::read(&mut r) {
                Ok(s) => break s,
                Err(_) if probe_len < file_len as usize && probe_len < 4 * 1024 * 1024 => {
                    let next = (probe_len * 2).min(file_len as usize);
                    buf.resize(next, 0);
                    file.read_exact(&mut buf[probe_len..next])
                        .map_err(|io| format!("read summary {}: {io}", path.display()))?;
                    probe_len = next;
                }
                Err(e) => return Err(format!("summary {}: {e}", path.display())),
            }
        };

        let header_size = usize::try_from(summary.total_header_size)
            .ok()
            .filter(|&n| n > 0 && (n as u64) <= file_len)
            .ok_or_else(|| {
                format!(
                    "invalid TotalHeaderSize {} in {} (file_len={file_len})",
                    summary.total_header_size,
                    path.display()
                )
            })?;

        if buf.len() < header_size {
            let have = buf.len();
            buf.resize(header_size, 0);
            file.read_exact(&mut buf[have..header_size])
                .map_err(|e| format!("read header {}: {e}", path.display()))?;
        }

        let pkg = Package::read(&buf[..header_size])
            .map_err(|e| format!("parse header {}: {e}", path.display()))?;

        let mut cdo_by_name = HashMap::new();
        let mut mesh_by_full_path = HashMap::new();
        let mut mesh_by_short_name = HashMap::new();
        let mut body_setup_by_outer = HashMap::new();

        for (i, exp) in pkg.exports.iter().enumerate() {
            let idx = i + 1;
            let obj_name = pkg.name(exp.object_name);
            let obj_lower = obj_name.to_ascii_lowercase();
            if (exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0) || obj_lower.starts_with("default__") {
                cdo_by_name.entry(obj_lower.clone()).or_insert(idx);
            }

            let cls = pkg.class_of(exp);
            if cls == "StaticMesh" {
                mesh_by_short_name.entry(obj_lower.clone()).or_insert(idx);
                if exp.outer > 0
                    && let Some(outer_exp) = pkg.exports.get((exp.outer - 1) as usize)
                {
                    let outer_pkg = pkg.name(outer_exp.object_name).to_ascii_lowercase();
                    mesh_by_full_path.entry((outer_pkg, obj_lower)).or_insert(idx);
                }
            } else if cls == "BodySetup" && exp.outer > 0 {
                body_setup_by_outer.entry(exp.outer).or_insert(idx);
            }
        }

        Ok(Self {
            path: path.to_path_buf(),
            file,
            file_len,
            pkg,
            cdo_by_name,
            mesh_by_full_path,
            mesh_by_short_name,
            body_setup_by_outer,
        })
    }

    fn read_range(&mut self, offset: u64, size: usize) -> Result<Vec<u8>, String> {
        let _end = offset
            .checked_add(size as u64)
            .filter(|&e| e <= self.file_len)
            .ok_or_else(|| {
                format!(
                    "read [{offset}, +{size}) outside {} ({} bytes)",
                    self.path.display(),
                    self.file_len
                )
            })?;
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|e| format!("seek {} to {offset}: {e}", self.path.display()))?;
        let mut out = vec![0u8; size];
        self.file
            .read_exact(&mut out)
            .map_err(|e| format!("read {} at {offset}+{size}: {e}", self.path.display()))?;
        Ok(out)
    }

    fn read_export_bytes(&mut self, exp: &Export) -> Result<Vec<u8>, String> {
        let off = u64::try_from(exp.serial_offset)
            .map_err(|_| format!("negative serial_offset {}", exp.serial_offset))?;
        let size = usize::try_from(exp.serial_size)
            .map_err(|_| format!("invalid serial_size {}", exp.serial_size))?;
        self.read_range(off, size)
    }

    fn find_cdo(&self, cdo_name_lower: &str) -> Option<usize> {
        self.cdo_by_name.get(cdo_name_lower).copied()
    }

    fn find_static_mesh(&self, pkg_path_lower: Option<&str>, obj_name_lower: &str) -> Option<usize> {
        if let Some(pkg_path) = pkg_path_lower {
            if let Some(&idx) = self
                .mesh_by_full_path
                .get(&(pkg_path.to_string(), obj_name_lower.to_string()))
            {
                return Some(idx);
            }
            // Standalone package files store their StaticMesh with outer == 0 (no Package wrapper export).
            if self.mesh_by_full_path.is_empty()
                && let Some(&idx) = self.mesh_by_short_name.get(obj_name_lower)
            {
                return Some(idx);
            }
            return None;
        }
        self.mesh_by_short_name.get(obj_name_lower).copied()
    }

    fn decode_mesh_body(&mut self, mesh_idx: usize) -> Result<Option<CachedMeshBody>, String> {
        let bs_idx = if let Some(&i) = self.body_setup_by_outer.get(&(mesh_idx as PackageIndex)) {
            Some(i)
        } else {
            // Fallback: check if the StaticMesh export carries an explicit `BodySetup` property.
            let mesh_exp = self.pkg.exports.get(mesh_idx - 1).cloned();
            if let Some(exp) = mesh_exp {
                let bytes = self.read_export_bytes(&exp)?;
                let body = self.pkg.read_body(&bytes, exp.class, exp.object_flags)?;
                body.props
                    .as_ref()
                    .and_then(|p| find_object_prop(&self.pkg, p, "BodySetup"))
                    .and_then(|i| usize::try_from(i).ok().filter(|&v| v > 0))
            } else {
                None
            }
        };

        let Some(bs_idx) = bs_idx else {
            return Ok(None);
        };
        let Some(bs_exp) = self.pkg.exports.get(bs_idx - 1).cloned() else {
            return Ok(None);
        };
        let bs_bytes = self.read_export_bytes(&bs_exp)?;
        let file = &mut self.file;
        let file_len = self.file_len;
        let path_ref = &self.path;
        let setup = decode_body_setup_from_export(&self.pkg, &bs_exp, &bs_bytes, |off, sz| {
            let _end = off
                .checked_add(sz as u64)
                .filter(|&e| e <= file_len)
                .ok_or_else(|| {
                    format!(
                        "bulk read [{off}, +{sz}) outside {} ({file_len} bytes)",
                        path_ref.display()
                    )
                })?;
            file.seek(SeekFrom::Start(off))
                .map_err(|e| format!("seek {} to {off}: {e}", path_ref.display()))?;
            let mut out = vec![0u8; sz];
            file.read_exact(&mut out)
                .map_err(|e| format!("read bulk {} at {off}+{sz}: {e}", path_ref.display()))?;
            Ok(out)
        })?;

        let default_filter = setup.default_filter;
        let geometry = BodyGeometry::from_body_setup(setup);
        if !geometry.has_simple() && !geometry.has_complex() {
            return Ok(None);
        }
        Ok(Some(CachedMeshBody { geometry, default_filter }))
    }
}

/// Mesh components and root facts extracted from one Blueprint CDO.
struct ExtractedCdo {
    root_scale: Vec3,
    my_static_mesh_parent: Option<Option<String>>,
    second_door_parent: Option<Option<String>>,
    components: Vec<ExtractedComponentRef>,
}

/// Extracted mesh component reference from a Blueprint CDO before resolving its `BodySetup`.
struct ExtractedComponentRef {
    component_name: String,
    local_transform: Transform,
    is_root: bool,
    custom_tag: Option<String>,
    relative_transform: Transform,
    parents: Vec<ResolvedAttachParent>,
    explicit_filter: Option<CollisionFilter>,
    mesh_ref: MeshRef,
}

enum MeshRef {
    /// External mesh import (`pkg_path` like `"/Game/PrimalEarth/.../SM_Stone_Floor"`, `obj_name` like `"SM_Stone_Floor"`).
    Import { pkg_path: Option<String>, obj_name: String },
    /// Same-package `StaticMesh` export (1-based export index).
    LocalExport { export_idx: usize, full_path: String },
}

/// Reusable, on-demand placed-structure collision resolver.
///
/// Lazily opens and caches only the package headers needed to resolve requested structure
/// Blueprints, and caches decoded [`ResolvedStructure`] and `StaticMesh` [`BodyGeometry`] entries
/// in memory so repeated lookups are O(1).
pub struct StructureResolver {
    content_roots: Vec<PathBuf>,
    cdo_bundle_paths: Vec<PathBuf>,
    mesh_bundle_paths: Vec<PathBuf>,
    opened_packages: HashMap<PathBuf, BoundedPackage>,
    mesh_cache: HashMap<String, Option<CachedMeshBody>>,
    structure_cache: HashMap<String, Option<ResolvedStructure>>,
}

impl StructureResolver {
    /// Creates a new resolver rooted at a UE4 `Content` directory (e.g. `ShooterGame/Content`).
    /// Also discovers the sibling `ShooterGame/SeekFreeContent` directory (or `content_dir` itself
    /// if the caller passed `SeekFreeContent` or `ShooterGame` directly).
    pub fn new(content_dir: impl AsRef<Path>) -> Self {
        let content_roots = discover_content_roots(content_dir.as_ref());
        let (cdo_bundle_paths, mesh_bundle_paths) = discover_core_bundles(&content_roots);
        Self {
            content_roots,
            cdo_bundle_paths,
            mesh_bundle_paths,
            opened_packages: HashMap::new(),
            mesh_cache: HashMap::new(),
            structure_cache: HashMap::new(),
        }
    }

    /// Resolves a placed structure Blueprint class (short class name like `"Floor_Stone_C"` or
    /// full UE4 object path like `"/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C"`)
    /// to its colliding [`BodyGeometry`] components and actor-local transforms.
    ///
    /// Returns `Ok(None)` when the class or its collision geometry cannot be found.
    pub fn resolve(&mut self, blueprint_class: &str) -> Result<Option<&ResolvedStructure>, String> {
        let Some((opt_pkg_path, class_name)) = parse_blueprint_class_name(blueprint_class) else {
            return Ok(None);
        };
        let cache_key = class_name.to_ascii_lowercase();
        if self.structure_cache.contains_key(&cache_key) {
            return Ok(self.structure_cache.get(&cache_key).and_then(|v| v.as_ref()));
        }

        let resolved = self.resolve_uncached(opt_pkg_path.as_deref(), &class_name)?;
        self.structure_cache.insert(cache_key.clone(), resolved);
        Ok(self.structure_cache.get(&cache_key).and_then(|v| v.as_ref()))
    }

    fn resolve_uncached(
        &mut self,
        opt_pkg_path: Option<&str>,
        class_name: &str,
    ) -> Result<Option<ResolvedStructure>, String> {
        let cdo_name_lower = format!("default__{}", class_name.to_ascii_lowercase());

        // 1. Locate the package containing the CDO: try standalone `/Game/...` package first if given,
        //    then lazily scan SeekFree CoreBlueprints bundles (`primalgamedata_bp.uasset` first).
        let mut cdo_location: Option<(PathBuf, usize)> = None;
        if let Some(pkg_path) = opt_pkg_path
            && let Some(disk_path) = resolve_game_asset_on_disk(&self.content_roots, pkg_path)
            && let Some(bp) = self.open_package(&disk_path)?
            && let Some(idx) = bp.find_cdo(&cdo_name_lower)
        {
            cdo_location = Some((disk_path, idx));
        }

        if cdo_location.is_none() {
            let candidates = self.cdo_bundle_paths.clone();
            for bundle_path in candidates {
                if let Some(bp) = self.open_package(&bundle_path)?
                    && let Some(idx) = bp.find_cdo(&cdo_name_lower)
                {
                    cdo_location = Some((bundle_path, idx));
                    break;
                }
            }
        }

        let Some((cdo_pkg_path, cdo_idx)) = cdo_location else {
            return Ok(None);
        };

        // 2. Extract StaticMeshComponent references and their Relative* actor-local transforms.
        let ExtractedCdo { root_scale, my_static_mesh_parent, second_door_parent, components: comp_refs } = {
            let bp = self
                .opened_packages
                .get_mut(&cdo_pkg_path)
                .ok_or_else(|| format!("missing opened package {}", cdo_pkg_path.display()))?;
            extract_cdo_mesh_components(bp, cdo_idx)?
        };
        if comp_refs.is_empty() {
            return Ok(None);
        }

        // 3. Resolve each referenced StaticMesh's BodySetup -> BodyGeometry.
        let mut components = Vec::with_capacity(comp_refs.len());
        for comp in comp_refs {
            let (mesh_path, cached_body) = match comp.mesh_ref {
                MeshRef::LocalExport { export_idx, full_path } => {
                    let body = {
                        let bp = self
                            .opened_packages
                            .get_mut(&cdo_pkg_path)
                            .ok_or_else(|| format!("missing opened package {}", cdo_pkg_path.display()))?;
                        bp.decode_mesh_body(export_idx)?
                    };
                    (full_path, body)
                }
                MeshRef::Import { pkg_path, obj_name } => {
                    let full_path = match &pkg_path {
                        Some(p) => format!("{p}.{obj_name}"),
                        None => obj_name.clone(),
                    };
                    let body = self.resolve_mesh_body(pkg_path.as_deref(), &obj_name)?;
                    (full_path, body)
                }
            };

            let Some(body) = cached_body else {
                continue;
            };
            let filter = comp.explicit_filter.unwrap_or(body.default_filter);
            components.push(ResolvedStructureComponent {
                component_name: comp.component_name,
                mesh_path,
                local_transform: comp.local_transform,
                is_root: comp.is_root,
                custom_tag: comp.custom_tag,
                relative_transform: comp.relative_transform,
                parents: comp.parents,
                filter,
                geometry: body.geometry,
            });
        }

        if components.is_empty() {
            return Ok(None);
        }

        Ok(Some(ResolvedStructure {
            class_name: class_name.to_string(),
            components,
            root_scale,
            my_static_mesh_parent,
            second_door_parent,
        }))
    }

    fn resolve_mesh_body(
        &mut self,
        pkg_path: Option<&str>,
        obj_name: &str,
    ) -> Result<Option<CachedMeshBody>, String> {
        let cache_key = match pkg_path {
            Some(p) => format!("{}.{}", p.to_ascii_lowercase(), obj_name.to_ascii_lowercase()),
            None => obj_name.to_ascii_lowercase(),
        };
        if let Some(cached) = self.mesh_cache.get(&cache_key) {
            return Ok(cached.clone());
        }

        let pkg_lower = pkg_path.map(str::to_ascii_lowercase);
        let obj_lower = obj_name.to_ascii_lowercase();
        let mut found: Option<CachedMeshBody> = None;

        // Try standalone `.uasset` on disk first when `/Game/...` path exists.
        if let Some(p) = pkg_path
            && let Some(disk_path) = resolve_game_asset_on_disk(&self.content_roots, p)
            && let Some(bp) = self.open_package(&disk_path)?
            && let Some(mesh_idx) = bp.find_static_mesh(pkg_lower.as_deref(), &obj_lower)
        {
            found = bp.decode_mesh_body(mesh_idx)?;
        }

        // Otherwise lazily search SeekFree mesh bundles (`meshbundle.uasset` first).
        if found.is_none() {
            let candidates = self.mesh_bundle_paths.clone();
            for bundle_path in candidates {
                if let Some(bp) = self.open_package(&bundle_path)?
                    && let Some(mesh_idx) = bp.find_static_mesh(pkg_lower.as_deref(), &obj_lower)
                    && let Some(body) = bp.decode_mesh_body(mesh_idx)?
                {
                    found = Some(body);
                    break;
                }
            }
        }

        self.mesh_cache.insert(cache_key, found.clone());
        Ok(found)
    }

    fn open_package(&mut self, path: &Path) -> Result<Option<&mut BoundedPackage>, String> {
        if !self.opened_packages.contains_key(path) {
            if !path.is_file() {
                return Ok(None);
            }
            let bp = BoundedPackage::open(path)?;
            self.opened_packages.insert(path.to_path_buf(), bp);
        }
        Ok(self.opened_packages.get_mut(path))
    }
}

/// Convenience one-shot wrapper around [`StructureResolver::resolve`].
/// Prefer holding a [`StructureResolver`] when resolving multiple structures so package headers
/// and decoded geometries are reused.
pub fn resolve_structure_collision(
    content_dir: &Path,
    blueprint_class: &str,
) -> Result<Option<ResolvedStructure>, String> {
    let mut resolver = StructureResolver::new(content_dir);
    Ok(resolver.resolve(blueprint_class)?.cloned())
}

/// Cooked properties of one export (`None` when it has none or fails to read).
fn export_props(bp: &mut BoundedPackage, idx: PackageIndex) -> Option<ark_package::props::Props> {
    let exp = bp.pkg.exports.get(usize::try_from(idx - 1).ok()?).cloned()?;
    let bytes = bp.read_export_bytes(&exp).ok()?;
    bp.pkg.read_body(&bytes, exp.class, exp.object_flags).ok()?.props
}

/// `AttachParent` of export `idx` relative to the root: `Some(None)` when it is the root.
fn attach_parent_name(bp: &mut BoundedPackage, idx: PackageIndex, root: Option<PackageIndex>) -> Option<Option<String>> {
    let props = export_props(bp, idx)?;
    let parent = find_object_prop(&bp.pkg, &props, "AttachParent").filter(|&p| p > 0);
    Some(match parent {
        Some(p) if Some(p) != root => bp.pkg.exports.get((p - 1) as usize).map(|e| bp.pkg.name(e.object_name)),
        _ => None,
    })
}

/// Extracts all `StaticMeshComponent` references and their actor-local `Relative*` transforms
/// from a Blueprint CDO export, plus the `RootComponent`'s template `RelativeScale3D`.
fn extract_cdo_mesh_components(bp: &mut BoundedPackage, cdo_idx: usize) -> Result<ExtractedCdo, String> {
    let mut extracted = ExtractedCdo {
        root_scale: Vec3::ONE,
        my_static_mesh_parent: None,
        second_door_parent: None,
        components: Vec::new(),
    };
    let Some(cdo_exp) = bp.pkg.exports.get(cdo_idx - 1).cloned() else {
        return Ok(extracted);
    };
    let cdo_bytes = bp.read_export_bytes(&cdo_exp)?;
    let cdo_body = bp.pkg.read_body(&cdo_bytes, cdo_exp.class, cdo_exp.object_flags)?;

    let (root_comp_idx, primary_mesh_idx) = if let Some(props) = &cdo_body.props {
        let root = find_object_prop(&bp.pkg, props, "RootComponent")
            .or_else(|| find_object_prop(&bp.pkg, props, "MyRootTransform"))
            .filter(|&i| i > 0);
        let primary = find_object_prop(&bp.pkg, props, "MyStaticMesh").filter(|&i| i > 0);
        (root, primary)
    } else {
        (None, None)
    };

    // A root without a cooked RelativeScale3D keeps the USceneComponent
    // constructor's (1, 1, 1).
    if let Some(root_idx) = root_comp_idx
        && let Some(root_exp) = bp.pkg.exports.get((root_idx - 1) as usize).cloned()
    {
        let root_bytes = bp.read_export_bytes(&root_exp)?;
        let root_body = bp.pkg.read_body(&root_bytes, root_exp.class, root_exp.object_flags)?;
        if let Some(props) = &root_body.props {
            extracted.root_scale = parse_component_transform(&bp.pkg, props).scale;
        }
    }
    // APrimalStructureDoor::Tick rotates MyStaticMesh's AttachParent, and
    // APrimalStructureDoor::PostInitializeComponents finds the SecondDoor mesh.
    if let Some(mesh) = primary_mesh_idx {
        extracted.my_static_mesh_parent = attach_parent_name(bp, mesh, root_comp_idx);
    }
    let second_door = bp.pkg.exports.iter().position(|exp| {
        exp.outer == cdo_idx as PackageIndex
            && bp.pkg.class_of(exp) == "StaticMeshComponent"
            && bp.pkg.name(exp.object_name) == "SecondDoor"
    });
    if let Some(i) = second_door {
        extracted.second_door_parent = attach_parent_name(bp, (i + 1) as PackageIndex, root_comp_idx);
    }

    // Collect candidate StaticMeshComponent exports owned by the CDO (`MyStaticMesh` first).
    let mut comp_indices: Vec<usize> = Vec::new();
    if let Some(p) = primary_mesh_idx {
        let idx = p as usize;
        if let Some(exp) = bp.pkg.exports.get(idx - 1)
            && is_structure_mesh_component_class(&bp.pkg.class_of(exp))
        {
            comp_indices.push(idx);
        }
    }

    let cdo_pkg_idx = cdo_idx as PackageIndex;
    for (i, exp) in bp.pkg.exports.iter().enumerate() {
        let idx = i + 1;
        if exp.outer == cdo_pkg_idx
            && !comp_indices.contains(&idx)
            && is_structure_mesh_component_class(&bp.pkg.class_of(exp))
        {
            comp_indices.push(idx);
        }
    }

    for comp_idx in comp_indices {
        let Some(comp_exp) = bp.pkg.exports.get(comp_idx - 1).cloned() else {
            continue;
        };
        let comp_bytes = bp.read_export_bytes(&comp_exp)?;
        let comp_body = bp.pkg.read_body(&comp_bytes, comp_exp.class, comp_exp.object_flags)?;
        let Some(props) = &comp_body.props else {
            continue;
        };
        let Some(mesh_idx) = find_object_prop(&bp.pkg, props, "StaticMesh") else {
            continue;
        };
        if mesh_idx == 0 {
            continue;
        }

        let explicit_filter = find_struct_prop(&bp.pkg, props, "BodyInstance")
            .filter(|bi| body_instance_is_explicit(&bp.pkg, bi))
            .map(|bi| parse_body_instance_filter(&bp.pkg, bi, CollisionFilter::block_all()));
        // A NoCollision template stays listed: APrimalStructure::SetStructureCollisionChannels
        // can give it a collision profile, and UPrimitiveComponent::SetCollisionProfileName
        // then recreates its physics state.
        let custom_tag = find_prop(&bp.pkg, props, "CustomTag")
            .and_then(|p| match p.value {
                ark_package::props::Value::Name(n) => Some(bp.pkg.name(n)),
                _ => None,
            })
            .filter(|tag| !tag.eq_ignore_ascii_case("None"));

        let relative_transform = parse_component_transform(&bp.pkg, props);
        let mut local_transform = relative_transform;
        let mut parents = Vec::new();
        let attach_parent = find_object_prop(&bp.pkg, props, "AttachParent");
        let component_name = bp.pkg.name(comp_exp.object_name);

        let mesh_ref = if mesh_idx < 0 {
            let (pkg_path, obj_name) = resolve_import_asset(&bp.pkg, mesh_idx);
            MeshRef::Import { pkg_path, obj_name }
        } else {
            let exp_idx = mesh_idx as usize;
            let full_path = resolve_export_asset_path(&bp.pkg, exp_idx);
            MeshRef::LocalExport { export_idx: exp_idx, full_path }
        };

        // Compose intermediate AttachParent Relative* transforms up to (but excluding) RootComponent.
        let mut cur_parent = attach_parent;
        let mut depth = 0usize;
        while let Some(p_idx) = cur_parent {
            if p_idx <= 0 || Some(p_idx) == root_comp_idx || depth >= 16 {
                break;
            }
            depth += 1;
            let Some(p_exp) = bp.pkg.exports.get((p_idx - 1) as usize).cloned() else {
                break;
            };
            let Ok(p_bytes) = bp.read_export_bytes(&p_exp) else {
                break;
            };
            let Ok(p_body) = bp.pkg.read_body(&p_bytes, p_exp.class, p_exp.object_flags) else {
                break;
            };
            let Some(p_props) = &p_body.props else {
                break;
            };
            let parent_xf = parse_component_transform(&bp.pkg, p_props);
            local_transform = local_transform.compose(parent_xf);
            parents.push(ResolvedAttachParent {
                component_name: bp.pkg.name(p_exp.object_name),
                transform: parent_xf,
                rotator: find_rotator_prop(&bp.pkg, p_props, "RelativeRotation").or_else(|| {
                    find_prop(&bp.pkg, p_props, "RelativeRotation").is_none().then_some([0.0; 3])
                }),
            });
            cur_parent = find_object_prop(&bp.pkg, p_props, "AttachParent");
        }

        extracted.components.push(ExtractedComponentRef {
            component_name,
            local_transform,
            is_root: root_comp_idx == Some(comp_idx as PackageIndex),
            custom_tag,
            relative_transform,
            parents,
            explicit_filter,
            mesh_ref,
        });
    }

    Ok(extracted)
}

fn is_structure_mesh_component_class(cls: &str) -> bool {
    cls == "StaticMeshComponent"
        || (cls.ends_with("StaticMeshComponent")
            && !cls.contains("Instanced")
            && !cls.contains("Foliage"))
}

fn resolve_import_asset(pkg: &Package, idx: PackageIndex) -> (Option<String>, String) {
    let Some(imp) = pkg.imports.get((-idx - 1) as usize) else {
        return (None, String::new());
    };
    let obj_name = pkg.name(imp.object_name);
    let mut cur = imp.outer;
    let mut pkg_path = None;
    let mut hops = 0;
    while cur < 0 && hops < 16 {
        hops += 1;
        let Some(outer) = pkg.imports.get((-cur - 1) as usize) else {
            break;
        };
        if pkg.name(outer.class_name) == "Package" || outer.outer == 0 {
            pkg_path = Some(pkg.name(outer.object_name));
            break;
        }
        cur = outer.outer;
    }
    (pkg_path, obj_name)
}

fn resolve_export_asset_path(pkg: &Package, export_idx: usize) -> String {
    let Some(exp) = pkg.exports.get(export_idx - 1) else {
        return String::new();
    };
    let obj_name = pkg.name(exp.object_name);
    if exp.outer > 0
        && let Some(outer) = pkg.exports.get((exp.outer - 1) as usize)
    {
        return format!("{}.{obj_name}", pkg.name(outer.object_name));
    }
    obj_name
}

/// Normalizes a Blueprint class name or UE4 object path into `(optional_package_path, class_name)`.
///
/// Examples:
/// - `"Floor_Stone_C"` -> `(None, "Floor_Stone_C")`
/// - `"Default__Floor_Stone_C"` -> `(None, "Floor_Stone_C")`
/// - `"/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C"`
///   -> `(Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone"), "Floor_Stone_C")`
pub(crate) fn parse_blueprint_class_name(raw: &str) -> Option<(Option<String>, String)> {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix("Class'").and_then(|v| v.strip_suffix('\'')) {
        s = inner.trim();
    } else if let Some(inner) = s.strip_prefix("BlueprintGeneratedClass'").and_then(|v| v.strip_suffix('\'')) {
        s = inner.trim();
    }
    if s.is_empty() {
        return None;
    }

    let (pkg_path, mut cls) = if let Some((pkg, obj)) = s.rsplit_once('.') {
        let pkg = pkg.trim();
        let pkg_opt = if pkg.is_empty() { None } else { Some(pkg.to_string()) };
        (pkg_opt, obj.trim())
    } else {
        (None, s)
    };

    // Strip any `Default__` prefix (case-insensitive) so both `Floor_Stone_C` and
    // `Default__Floor_Stone_C` normalize to `Floor_Stone_C`.
    if cls.get(..9).is_some_and(|prefix| prefix.eq_ignore_ascii_case("default__")) {
        cls = &cls[9..];
    }
    if cls.is_empty() {
        return None;
    }
    Some((pkg_path, cls.to_string()))
}

fn discover_content_roots(content_dir: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    candidates.push(content_dir.to_path_buf());
    if let Some(parent) = content_dir.parent() {
        candidates.push(parent.join("SeekFreeContent"));
        candidates.push(parent.join("seekfreecontent"));
    }
    candidates.push(content_dir.join("SeekFreeContent"));
    candidates.push(content_dir.join("seekfreecontent"));
    candidates.push(content_dir.join("Content"));

    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen_canon: Vec<PathBuf> = Vec::new();
    for dir in candidates {
        if !dir.is_dir() {
            continue;
        }
        let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen_canon.contains(&canon) {
            seen_canon.push(canon);
            out.push(dir);
        }
    }
    out
}

/// Discovers SeekFree `PrimalEarth/CoreBlueprints/*.uasset` bundle files, ordered so
/// `primalgamedata_bp.uasset` is checked first for CDOs and `meshbundle.uasset` is checked first
/// for `StaticMesh` `BodySetup`s.
fn discover_core_bundles(content_roots: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut all_bundles = Vec::new();
    let mut seen_canon: Vec<PathBuf> = Vec::new();

    for root in content_roots {
        let core_dir = root.join("PrimalEarth").join("CoreBlueprints");
        let Ok(entries) = std::fs::read_dir(&core_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_uasset = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("uasset"));
            if !is_uasset {
                continue;
            }
            let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_canon.contains(&canon) {
                seen_canon.push(canon);
                all_bundles.push(path);
            }
        }
    }

    all_bundles.sort();

    let mut cdo_bundles = Vec::with_capacity(all_bundles.len());
    let mut mesh_bundles = Vec::with_capacity(all_bundles.len());

    // Priority order for CDO lookup: primalgamedata_bp.uasset first, other non-meshbundle bundles next.
    for p in &all_bundles {
        let name = file_name_lower(p);
        if name == "primalgamedata_bp.uasset" {
            cdo_bundles.push(p.clone());
        }
    }
    for p in &all_bundles {
        let name = file_name_lower(p);
        if name != "primalgamedata_bp.uasset" && name != "meshbundle.uasset" {
            cdo_bundles.push(p.clone());
        }
    }

    // Priority order for StaticMesh BodySetup lookup: meshbundle.uasset first, then other bundles.
    for p in &all_bundles {
        let name = file_name_lower(p);
        if name == "meshbundle.uasset" {
            mesh_bundles.push(p.clone());
        }
    }
    for p in &all_bundles {
        let name = file_name_lower(p);
        if name != "meshbundle.uasset" {
            mesh_bundles.push(p.clone());
        }
    }

    (cdo_bundles, mesh_bundles)
}

fn file_name_lower(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Maps a `/Game/...` package path to a standalone `.uasset` file under any content root.
fn resolve_game_asset_on_disk(content_roots: &[PathBuf], game_pkg_path: &str) -> Option<PathBuf> {
    let rel = game_pkg_path
        .strip_prefix("/Game/")
        .or_else(|| game_pkg_path.strip_prefix("/game/"))?;
    if rel.contains(['\\', ':']) || rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    let rel_uasset = format!("{rel}.uasset");
    for root in content_roots {
        let candidate = root.join(&rel_uasset);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{CollisionChannel, QueryFilter};
    use crate::geometry::{GeometryStore, ShapeGeometry};
    use crate::math::Quat;
    use crate::scene::StaticSceneBuilder;

    #[test]
    fn parse_blueprint_class_name_handles_short_full_and_cdo_forms() {
        assert_eq!(
            parse_blueprint_class_name("Floor_Stone_C"),
            Some((None, "Floor_Stone_C".into()))
        );
        assert_eq!(
            parse_blueprint_class_name("Default__Floor_Stone_C"),
            Some((None, "Floor_Stone_C".into()))
        );
        assert_eq!(
            parse_blueprint_class_name(
                "/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C"
            ),
            Some((
                Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone".into()),
                "Floor_Stone_C".into()
            ))
        );
        assert_eq!(
            parse_blueprint_class_name(
                "BlueprintGeneratedClass'/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C'"
            ),
            Some((
                Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone".into()),
                "Floor_Stone_C".into()
            ))
        );
        assert_eq!(parse_blueprint_class_name(""), None);
        assert_eq!(parse_blueprint_class_name("Default__"), None);
    }

    #[test]
    fn missing_content_dir_returns_none_without_fabricating_geometry() {
        let missing = Path::new("this_content_dir_does_not_exist_openark_test");
        let mut resolver = StructureResolver::new(missing);
        assert!(resolver.resolve("Floor_Stone_C").unwrap().is_none());
        // Cached negative lookup stays None.
        assert!(resolver.resolve("Floor_Stone_C").unwrap().is_none());
    }

    #[test]
    #[ignore = "private installed content: set OPENARK_CONTENT_DIR"]
    fn resolves_the_stone_door_pivot() {
        let content_dir = PathBuf::from(std::env::var_os("OPENARK_CONTENT_DIR").expect("set OPENARK_CONTENT_DIR"));
        let mut resolver = StructureResolver::new(&content_dir);
        let door = resolver.resolve("Door_Stone_C").unwrap().expect("Door_Stone_C").clone();
        // APrimalStructureDoor::BeginPlay (0x14098c060) pivots the
        // MyStaticMesh attach parent; the Door_Stone_C CDO names `DoorRoot`.
        assert_eq!(door.my_static_mesh_parent, Some(Some("DoorRoot".to_owned())));
        assert_eq!(door.second_door_parent, None);
        assert_eq!(door.root_scale, Vec3::ONE);
        let [leaf] = door.components.as_slice() else {
            panic!("Door_Stone_C has one collision component: {:?}", door.components.len())
        };
        assert!(leaf.component_name.eq_ignore_ascii_case("StructureMesh"));
        assert!(!leaf.is_root);
        assert_eq!(leaf.custom_tag, None);
        let [pivot] = leaf.parents.as_slice() else {
            panic!("StructureMesh hangs under DoorRoot only: {:?}", leaf.parents.len())
        };
        assert!(pivot.component_name.eq_ignore_ascii_case("DoorRoot"));
        assert_eq!(pivot.rotator, Some([0.0; 3]));
        assert!((pivot.transform.translation - Vec3::ZERO).len() < 1e-4);
        // The leaf sits 61.4 along +Y of the pivot, 96 up, turned 180 yaw.
        assert!((leaf.relative_transform.translation - Vec3::new(-0.99994, 61.42482, 96.0)).len() < 1e-3);
        assert!((leaf.relative_transform.scale - Vec3::new(1.0, 1.025, 1.0)).len() < 1e-4);
    }

    #[test]
    #[ignore = "private installed content: set OPENARK_CONTENT_DIR"]
    fn resolves_real_floor_stone_and_distinguishes_other_or_missing_structures() {
        let content_dir = PathBuf::from(std::env::var_os("OPENARK_CONTENT_DIR").expect("set OPENARK_CONTENT_DIR"));
        let mut resolver = StructureResolver::new(&content_dir);

        // 1. Resolve Floor_Stone_C at runtime from cooked bundles.
        let floor = resolver
            .resolve("Floor_Stone_C")
            .expect("resolve Floor_Stone_C")
            .expect("Floor_Stone_C must resolve from SeekFreeContent")
            .clone();
        assert_eq!(floor.class_name, "Floor_Stone_C");
        let comp = floor.primary().expect("Floor_Stone_C primary component");
        assert!(comp.component_name.eq_ignore_ascii_case("StructureMesh"));
        assert!(
            comp.mesh_path.ends_with("SM_Stone_Floor"),
            "unexpected mesh path: {}",
            comp.mesh_path
        );
        // Component RelativeScale3D is (1, 1, 0.95) and RelativeLocation is (0, 0, 0) (not stale ComponentToWorld).
        assert!((comp.local_transform.translation - Vec3::ZERO).len() < 1e-4);
        assert!((comp.local_transform.scale - Vec3::new(1.0, 1.0, 0.95)).len() < 1e-4);
        // APrimalStructure::APrimalStructure attaches StructureMesh under SceneRoot.
        assert!(!comp.is_root);
        assert_eq!(floor.root_scale, Vec3::ONE);
        assert_eq!(comp.geometry.convexes.len(), 1);

        // Local Z range after component scale: -78.995..54.262.
        let local_bounds = comp.local_bounds();
        assert!(
            (local_bounds.min.z - (-78.995)).abs() < 0.002,
            "expected local min.z ~ -78.995, got {}",
            local_bounds.min.z
        );
        assert!(
            (local_bounds.max.z - 54.262).abs() < 0.002,
            "expected local max.z ~ 54.262, got {}",
            local_bounds.max.z
        );

        // World support at -14305.233 given actor Z = -14359.4951, verified via StaticScene trace + capsule sweep.
        let actor_z = -14359.4951f32;
        let actor_xf = Transform::from_translation(Vec3::new(0.0, 0.0, actor_z));
        let world_xf = comp.world_transform(actor_xf);

        let mut store = GeometryStore::new();
        let shape_id = store.add(ShapeGeometry::Body(comp.geometry.clone()));
        let mut builder = StaticSceneBuilder::new(store);
        builder.add_body(shape_id, world_xf, comp.filter, 1);
        let scene = builder.build();

        let query = QueryFilter::by_channel(CollisionChannel::PlayerPawn);
        let hit = scene
            .line_trace_single(
                Vec3::new(0.0, 0.0, actor_z + 300.0),
                Vec3::new(0.0, 0.0, actor_z - 300.0),
                &query,
            )
            .expect("downward trace must hit Floor_Stone_C top surface");
        assert!(
            (hit.impact_point.z - (-14305.233)).abs() < 0.002,
            "expected support z ~ -14305.233, got {}",
            hit.impact_point.z
        );

        // PlayerPawnTest has a 45 cm radius and 41 cm half-segment.
        let sweep = scene
            .sweep_capsule(
                Vec3::new(0.0, 0.0, actor_z + 300.0),
                Vec3::new(0.0, 0.0, actor_z - 300.0),
                45.0,
                41.0,
                Quat::IDENTITY,
                &query,
            )
            .expect("capsule sweep must land on Floor_Stone_C");
        assert!(!sweep.start_penetrating);
        assert!(
            (sweep.location.z - (-14305.233 + 86.0)).abs() < 0.05,
            "expected capsule center z ~ {}, got {}",
            -14305.233 + 86.0,
            sweep.location.z
        );

        // 2. Full /Game/... path form resolves to the same Floor_Stone_C body.
        let floor_full = resolver
            .resolve("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Floor_Stone_C")
            .expect("resolve full path")
            .expect("full path Floor_Stone_C must resolve");
        assert_eq!(floor_full.primary().unwrap().local_bounds(), local_bounds);

        // 3. Different structure (Wall_Stone_C and Ceiling_Stone_C) resolves to a distinct body & bounds.
        let wall = resolver
            .resolve("Wall_Stone_C")
            .expect("resolve Wall_Stone_C")
            .expect("Wall_Stone_C must resolve")
            .clone();
        let wall_bounds = wall.local_bounds();
        assert_ne!(
            wall.primary().unwrap().mesh_path,
            comp.mesh_path,
            "Wall_Stone_C must not reuse SM_Stone_Floor"
        );
        assert!(
            (wall_bounds.max.z - local_bounds.max.z).abs() > 10.0,
            "Wall_Stone_C bounds {wall_bounds:?} should differ from Floor_Stone_C {local_bounds:?}"
        );

        let ceiling = resolver
            .resolve("Ceiling_Stone_C")
            .expect("resolve Ceiling_Stone_C")
            .expect("Ceiling_Stone_C must resolve")
            .clone();
        let ceiling_bounds = ceiling.local_bounds();
        assert_ne!(
            ceiling.primary().unwrap().mesh_path,
            comp.mesh_path,
            "Ceiling_Stone_C must not reuse SM_Stone_Floor"
        );
        assert!(
            (ceiling_bounds.max.z - local_bounds.max.z).abs() > 10.0,
            "Ceiling_Stone_C bounds {ceiling_bounds:?} should differ from Floor_Stone_C {local_bounds:?}"
        );

        // 4. Missing / nonexistent structure class returns Ok(None) (no fabricated geometry).
        assert!(
            resolver
                .resolve("NonExistent_Structure_OpenARK_Test_C")
                .expect("missing class should not error")
                .is_none()
        );
    }
}
