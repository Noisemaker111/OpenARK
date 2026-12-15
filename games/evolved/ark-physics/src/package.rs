//! Extracts cooked collision geometry and static placements directly from UE 4.5 / ARK `.uasset`
//! and `.umap` packages decoded by [`ark_package`].
//!
//! Verified against real ARK server content (`ShooterGame/Content/PrimalEarth/**` and
//! `Maps/TheIslandSubMaps/*.umap`):
//! - `UBodySetup`: `AggGeom` (`FKSphereElem`, `FKBoxElem`, `FKSphylElem`, `FKConvexElem`) +
//!   `BodySetupGuid` + `FFormatContainer` (`PhysXPC` bulk payload, inline or at `BulkDataStartOffset`)
//! - `ULandscapeHeightfieldCollisionComponent`: `CollisionSizeQuads`, `CollisionScale`,
//!   `ComponentToWorld`, `CachedLocalBox`, `bCooked`, `CookedCollisionData` (`PxHeightField`)
//! - `UStaticMeshComponent` & `U(Hierarchical)InstancedStaticMeshComponent`: mesh asset ref,
//!   `BodyInstance` collision profile, component transform, and `PerInstanceSMData` (80 B/instance)

use ark_package::props::{Prop, Props, Tag, Value};
use ark_package::{Export, Package, PackageIndex};
use ue_archive::Reader;

use crate::channel::{
    CollisionChannel, CollisionEnabled, CollisionFilter, CollisionResponse, CollisionTraceFlag,
};
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::physx::{PhysXFormatData, PxHeightField};

/// UE4 `EBulkDataFlags::BULKDATA_PayloadAtEndOfFile` (verified on ARK cooked StaticMeshes: flags = 0x1).
const BULKDATA_PAYLOAD_AT_END_OF_FILE: u32 = 0x0001;
/// UE4 `EBulkDataFlags::BULKDATA_StoreInSeparateFile` (0x0100).
const BULKDATA_STORE_IN_SEPARATE_FILE: u32 = 0x0100;
/// UE4 `EBulkDataFlags::BULKDATA_PayloadInSeperateFile` (not used in ASE 4.5).
const BULKDATA_FORCE_INLINE_PAYLOAD: u32 = 0x0040;

/// Simple sphere primitive (`FKSphereElem`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SphereElem {
    pub center: Vec3,
    pub radius: f32,
}

/// Simple oriented box primitive (`FKBoxElem`, where `extents` are half-extents = `(X/2, Y/2, Z/2)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxElem {
    pub center: Vec3,
    pub rotation: Quat,
    pub half_extents: Vec3,
}

/// Simple capsule primitive (`FKSphylElem`, where `half_height` is `Length * 0.5`, segment half-length).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapsuleElem {
    pub center: Vec3,
    pub rotation: Quat,
    pub radius: f32,
    pub half_height: f32,
}

/// Uncooked convex element metadata from `AggGeom.ConvexElems` (`FKConvexElem`).
#[derive(Clone, Debug)]
pub struct ConvexElemMeta {
    pub vertices: Vec<Vec3>,
    pub bounds: Aabb,
    pub transform: Transform,
}

/// Aggregate simple collision shapes (`FKAggregateGeom`).
#[derive(Clone, Debug, Default)]
pub struct AggregateGeom {
    pub spheres: Vec<SphereElem>,
    pub boxes: Vec<BoxElem>,
    pub capsules: Vec<CapsuleElem>,
    pub convex_meta: Vec<ConvexElemMeta>,
}

/// Decoded `UBodySetup` export from an ARK `.uasset`/`.umap`.
#[derive(Clone, Debug)]
pub struct ExtractedBodySetup {
    pub export_name: String,
    pub owner_name: String,
    pub guid: [u8; 16],
    pub trace_flag: CollisionTraceFlag,
    pub double_sided: bool,
    pub default_filter: CollisionFilter,
    pub agg_geom: AggregateGeom,
    pub cooked_physx: Option<PhysXFormatData>,
}

/// Decoded `ULandscapeHeightfieldCollisionComponent` export from an ARK `.umap`.
#[derive(Clone, Debug)]
pub struct ExtractedHeightfield {
    pub export_name: String,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub collision_size_quads: i32,
    pub collision_scale: f32,
    pub cached_local_box: Option<Aabb>,
    pub transform: Transform,
    pub filter: CollisionFilter,
    pub heightfield: PxHeightField,
    pub cooked_material_indices: Vec<PackageIndex>,
}

/// Static mesh component placement extracted from a `.umap`.
#[derive(Clone, Debug)]
pub struct StaticMeshPlacement {
    pub export_name: String,
    pub mesh_path: String,
    pub transform: Transform,
    pub filter: CollisionFilter,
}

/// Instanced static mesh group (`UInstancedStaticMeshComponent` / `UHierarchicalInstancedStaticMeshComponent`).
#[derive(Clone, Debug)]
pub struct InstancedMeshGroup {
    pub export_name: String,
    pub mesh_path: String,
    pub component_transform: Transform,
    pub filter: CollisionFilter,
    /// Per-instance transforms in component-local space (compose with `component_transform` for world).
    pub instances: Vec<Transform>,
}

/// All collision assets & static placements extracted from one `.uasset`/`.umap`.
#[derive(Clone, Debug, Default)]
pub struct PackageCollision {
    pub body_setups: Vec<ExtractedBodySetup>,
    pub heightfields: Vec<ExtractedHeightfield>,
    pub static_meshes: Vec<StaticMeshPlacement>,
    pub instanced_meshes: Vec<InstancedMeshGroup>,
    pub warnings: Vec<String>,
}

/// Parses an ARK `.uasset`/`.umap` byte buffer and extracts all collision setups, heightfields,
/// and static/instanced mesh placements.
pub fn extract_package_collision(pkg_bytes: &[u8]) -> Result<PackageCollision, String> {
    let pkg = Package::read(pkg_bytes)?;
    let mut out = PackageCollision::default();

    // Pre-scan Landscape actors' BodyInstance filters so child HeightfieldCollisionComponents inherit them.
    let mut landscape_filters: Vec<(PackageIndex, CollisionFilter)> = Vec::new();
    for (idx, exp) in pkg.exports.iter().enumerate() {
        let cls = pkg.class_of(exp);
        if cls == "Landscape" || cls == "LandscapeProxy" || cls == "LandscapeStreamingProxy" {
            if let Ok(data) = pkg.export_data(pkg_bytes, exp)
                && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
                && let Some(props) = &body.props
                && let Some(bi) = find_struct_prop(&pkg, props, "BodyInstance")
            {
                let mut f = parse_body_instance_filter(&pkg, bi, CollisionFilter::ground_terrain());
                if f.enabled == CollisionEnabled::NoCollision {
                    f = CollisionFilter::ground_terrain();
                }
                landscape_filters.push((idx as PackageIndex + 1, f));
            }
        }
    }

    for exp in &pkg.exports {
        let cls = pkg.class_of(exp);
        match cls.as_str() {
            "BodySetup" => match decode_body_setup(&pkg, pkg_bytes, exp) {
                Ok(bs) => out.body_setups.push(bs),
                Err(e) => out.warnings.push(format!("BodySetup {}: {e}", pkg.name(exp.object_name))),
            },
            "LandscapeHeightfieldCollisionComponent" => {
                let inherited = landscape_filters
                    .iter()
                    .find(|(id, _)| *id == exp.outer)
                    .map(|(_, f)| *f)
                    .unwrap_or_else(CollisionFilter::ground_terrain);
                match decode_heightfield(&pkg, pkg_bytes, exp, inherited) {
                    Ok(Some(hf)) => out.heightfields.push(hf),
                    Ok(None) => {}
                    Err(e) => out.warnings.push(format!(
                        "LandscapeHeightfieldCollisionComponent {}: {e}",
                        pkg.name(exp.object_name)
                    )),
                }
            }
            "StaticMeshComponent" => {
                if let Ok(Some(sm)) = decode_static_mesh_component(&pkg, pkg_bytes, exp) {
                    out.static_meshes.push(sm);
                }
            }
            "InstancedStaticMeshComponent" | "HierarchicalInstancedStaticMeshComponent" => {
                match decode_instanced_mesh_component(&pkg, pkg_bytes, exp) {
                    Ok(Some(group)) => out.instanced_meshes.push(group),
                    Ok(None) => {}
                    Err(e) => out.warnings.push(format!("{cls} {}: {e}", pkg.name(exp.object_name))),
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn decode_body_setup(pkg: &Package, pkg_bytes: &[u8], exp: &Export) -> Result<ExtractedBodySetup, String> {
    let data = pkg.export_data(pkg_bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    let export_name = pkg.name(exp.object_name);
    let owner_name = object_ref_name(pkg, exp.outer);

    let mut trace_flag = CollisionTraceFlag::UseDefault;
    let mut double_sided = false;
    let mut default_filter = CollisionFilter::block_all();
    let mut agg_geom = AggregateGeom::default();

    if let Some(props) = &body.props {
        if let Some(p) = find_prop(pkg, props, "CollisionTraceFlag")
            && let Value::Enum(n) = p.value
            && let Some(tf) = CollisionTraceFlag::from_name(&pkg.name(n))
        {
            trace_flag = tf;
        }
        if let Some(p) = find_prop(pkg, props, "bDoubleSidedGeometry")
            && let Tag::Bool(v) = p.tag
        {
            double_sided = v != 0;
        }
        if let Some(bi) = find_struct_prop(pkg, props, "DefaultInstance") {
            default_filter = parse_body_instance_filter(pkg, bi, CollisionFilter::block_all());
        }
        if let Some(ag) = find_struct_prop(pkg, props, "AggGeom") {
            agg_geom = parse_agg_geom(pkg, ag);
        }
    }

    // Native UBodySetup::Serialize tail (verified against ShooterGameServer.pdb 0x029403a0):
    //   BodySetupGuid (16B)
    //   bCooked (u32, when UE4Ver >= 0x7e)
    //   if bCooked != 0:
    //     bHasCookedCollisionData (u32, when UE4Ver >= 0x11f)
    //     FFormatContainer::Serialize:
    //       num_formats (i32)
    //       for each: format_name (FName, 8B) + FByteBulkData (flags u32, elem_count i32, size_on_disk i32, offset i64, [inline payload])
    let mut r = Reader::new(body.native);
    let guid = if r.remaining() >= 16 { r.guid()? } else { [0u8; 16] };
    let mut cooked_physx = None;

    if r.remaining() >= 4 {
        let b_cooked = r.u32()?;
        if b_cooked != 0 && r.remaining() >= 8 {
            let _b_has_cooked = r.u32()?;
            let num_formats = r.i32()?;
            if num_formats < 0 || num_formats > 32 {
                return Err(format!("invalid FFormatContainer format count {num_formats}"));
            }
            for _ in 0..num_formats {
                let fmt_name = pkg.name(r.name()?);
                let bulk_bytes = read_byte_bulk_data(&mut r, pkg, pkg_bytes)?;
                if fmt_name.eq_ignore_ascii_case("PhysXPC") && !bulk_bytes.is_empty() {
                    cooked_physx = Some(PhysXFormatData::read(bulk_bytes)?);
                }
            }
        }
    }

    Ok(ExtractedBodySetup {
        export_name,
        owner_name,
        guid,
        trace_flag,
        double_sided,
        default_filter,
        agg_geom,
        cooked_physx,
    })
}

fn read_byte_bulk_data<'a>(r: &mut Reader<'a>, pkg: &Package, pkg_bytes: &'a [u8]) -> Result<&'a [u8], String> {
    let flags = r.u32()?;
    let element_count = r.i32()?;
    let size_on_disk = r.i32()?;
    let offset_in_file = if pkg.summary.file_version_ue4 >= 0xc6 {
        r.i64()?
    } else {
        r.i32()? as i64
    };

    if element_count <= 0 || size_on_disk <= 0 {
        return Ok(&[]);
    }
    let size = usize::try_from(size_on_disk).map_err(|_| format!("invalid bulk size {size_on_disk}"))?;

    if flags & BULKDATA_STORE_IN_SEPARATE_FILE != 0 {
        return Ok(&[]);
    }
    if flags & BULKDATA_PAYLOAD_AT_END_OF_FILE != 0 && flags & BULKDATA_FORCE_INLINE_PAYLOAD == 0 {
        // In UE 4.5 cooked packages, offset_in_file for BULKDATA_PayloadAtEndOfFile is relative to
        // BulkDataStartOffset when < BulkDataStartOffset, or an absolute offset in older builds.
        let bulk_base = pkg.summary.bulk_data_start();
        let abs_off = if offset_in_file < bulk_base {
            bulk_base.checked_add(offset_in_file)
        } else {
            Some(offset_in_file)
        };
        let start = abs_off
            .and_then(|o| usize::try_from(o).ok())
            .ok_or_else(|| format!("invalid bulk file offset {offset_in_file} (base {bulk_base})"))?;
        let end = start
            .checked_add(size)
            .filter(|&e| e <= pkg_bytes.len())
            .ok_or_else(|| format!("bulk payload [{start}, +{size}) outside file ({})", pkg_bytes.len()))?;
        Ok(&pkg_bytes[start..end])
    } else {
        r.bytes(size)
    }
}

fn decode_heightfield(
    pkg: &Package,
    pkg_bytes: &[u8],
    exp: &Export,
    inherited_filter: CollisionFilter,
) -> Result<Option<ExtractedHeightfield>, String> {
    let data = pkg.export_data(pkg_bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    let export_name = pkg.name(exp.object_name);

    let mut section_base_x = 0i32;
    let mut section_base_y = 0i32;
    let mut collision_size_quads = 0i32;
    let mut collision_scale = 1.0f32;
    let mut cached_local_box = None;
    let mut transform = Transform::IDENTITY;
    let mut filter = inherited_filter;

    if let Some(props) = &body.props {
        if let Some(v) = find_i32_prop(pkg, props, "SectionBaseX") {
            section_base_x = v;
        }
        if let Some(v) = find_i32_prop(pkg, props, "SectionBaseY") {
            section_base_y = v;
        }
        if let Some(v) = find_i32_prop(pkg, props, "CollisionSizeQuads") {
            collision_size_quads = v;
        }
        if let Some(v) = find_f32_prop(pkg, props, "CollisionScale") {
            collision_scale = v;
        }
        if let Some(p) = find_prop(pkg, props, "CachedLocalBox")
            && let Value::Binary(b) = &p.value
            && b.len() >= 25
        {
            cached_local_box = parse_fbox(b);
        }
        if let Some(ctw) = find_struct_prop(pkg, props, "ComponentToWorld") {
            transform = parse_transform_props(pkg, ctw);
        } else {
            transform = parse_component_transform(pkg, props);
        }
        if let Some(bi) = find_struct_prop(pkg, props, "BodyInstance") {
            filter = parse_body_instance_filter(pkg, bi, inherited_filter);
        }
    }

    // Native ULandscapeHeightfieldCollisionComponent::Serialize (verified at 0x02838650):
    //   bCooked (u32)
    //   if bCooked != 0:
    //     CookedCollisionData: TArray<u8> (i32 len + bytes -> PxHeightField)
    //     CookedPhysicalMaterials: TArray<PackageIndex> (i32 len + i32[])
    let mut r = Reader::new(body.native);
    if r.remaining() < 4 {
        return Ok(None);
    }
    let b_cooked = r.u32()?;
    if b_cooked == 0 {
        return Ok(None);
    }
    let cooked_len = r.count()?;
    if cooked_len == 0 {
        return Ok(None);
    }
    let cooked_bytes = r.bytes(cooked_len)?;
    let heightfield = PxHeightField::read(cooked_bytes, collision_scale)?;

    let mut cooked_material_indices = Vec::new();
    if r.remaining() >= 4 {
        let mat_count = r.count()?;
        cooked_material_indices.reserve(mat_count);
        for _ in 0..mat_count {
            cooked_material_indices.push(r.i32()?);
        }
    }

    Ok(Some(ExtractedHeightfield {
        export_name,
        section_base_x,
        section_base_y,
        collision_size_quads,
        collision_scale,
        cached_local_box,
        transform,
        filter,
        heightfield,
        cooked_material_indices,
    }))
}

fn decode_static_mesh_component(
    pkg: &Package,
    pkg_bytes: &[u8],
    exp: &Export,
) -> Result<Option<StaticMeshPlacement>, String> {
    let data = pkg.export_data(pkg_bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    let Some(props) = &body.props else {
        return Ok(None);
    };
    let Some(mesh_idx) = find_object_prop(pkg, props, "StaticMesh") else {
        return Ok(None);
    };
    if mesh_idx == 0 {
        return Ok(None);
    }
    let mesh_path = resolve_asset_path(pkg, mesh_idx);
    let transform = if let Some(ctw) = find_struct_prop(pkg, props, "ComponentToWorld") {
        parse_transform_props(pkg, ctw)
    } else {
        parse_component_transform(pkg, props)
    };
    let filter = find_struct_prop(pkg, props, "BodyInstance")
        .map(|bi| parse_body_instance_filter(pkg, bi, CollisionFilter::block_all()))
        .unwrap_or_else(CollisionFilter::block_all);

    Ok(Some(StaticMeshPlacement {
        export_name: pkg.name(exp.object_name),
        mesh_path,
        transform,
        filter,
    }))
}

fn decode_instanced_mesh_component(
    pkg: &Package,
    pkg_bytes: &[u8],
    exp: &Export,
) -> Result<Option<InstancedMeshGroup>, String> {
    let data = pkg.export_data(pkg_bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    let Some(props) = &body.props else {
        return Ok(None);
    };
    let Some(mesh_idx) = find_object_prop(pkg, props, "StaticMesh") else {
        return Ok(None);
    };
    if mesh_idx == 0 {
        return Ok(None);
    }
    let mesh_path = resolve_asset_path(pkg, mesh_idx);
    let component_transform = if let Some(ctw) = find_struct_prop(pkg, props, "ComponentToWorld") {
        parse_transform_props(pkg, ctw)
    } else {
        parse_component_transform(pkg, props)
    };
    let filter = find_struct_prop(pkg, props, "BodyInstance")
        .map(|bi| parse_body_instance_filter(pkg, bi, CollisionFilter::block_all()))
        .unwrap_or_else(CollisionFilter::block_all);

    // Native UInstancedStaticMeshComponent::Serialize (verified on A1_Near.umap export 44):
    //   UStaticMeshComponent::Serialize writes LODData count (u32, typically 0),
    //   followed by PerInstanceSMData.BulkSerialize: elem_size (i32 = 80), count (i32),
    //   count * 80 bytes (64B FMatrix + 8B LightmapUVBias + 8B ShadowmapUVBias).
    let mut instances = Vec::new();
    let native = body.native;
    if native.len() >= 12 {
        let mut r = Reader::new(native);
        // Skip UStaticMeshComponent LODData count if leading u32 == 0 and next u32 == 80.
        let first = r.i32()?;
        let (elem_size, count) = if first == 0 && r.remaining() >= 8 {
            let es = r.i32()?;
            let cnt = r.i32()?;
            (es, cnt)
        } else {
            let cnt = r.i32()?;
            (first, cnt)
        };
        if elem_size == 80 && count > 0 {
            let count = count as usize;
            if r.remaining() >= count * 80 {
                instances.reserve(count);
                for _ in 0..count {
                    let mut m = [[0.0f32; 4]; 4];
                    for row in &mut m {
                        for cell in row {
                            *cell = r.f32()?;
                        }
                    }
                    let _uvs = r.bytes(16)?; // LightmapUVBias + ShadowmapUVBias
                    instances.push(Transform::from_ue_matrix(m));
                }
            }
        }
    }

    Ok(Some(InstancedMeshGroup {
        export_name: pkg.name(exp.object_name),
        mesh_path,
        component_transform,
        filter,
        instances,
    }))
}

fn parse_agg_geom(pkg: &Package, ag: &Props) -> AggregateGeom {
    let mut out = AggregateGeom::default();
    if let Some(arr) = find_array_prop(pkg, ag, "SphereElems") {
        for v in arr {
            if let Value::Struct(s) = v {
                let center = find_vec3_prop(pkg, s, "Center").unwrap_or(Vec3::ZERO);
                let radius = find_f32_prop(pkg, s, "Radius").unwrap_or(0.0);
                if radius > 0.0 {
                    out.spheres.push(SphereElem { center, radius });
                }
            }
        }
    }
    if let Some(arr) = find_array_prop(pkg, ag, "BoxElems") {
        for v in arr {
            if let Value::Struct(s) = v {
                let center = find_vec3_prop(pkg, s, "Center").unwrap_or(Vec3::ZERO);
                let rotation = find_quat_or_rotator_prop(pkg, s, "Orientation")
                    .or_else(|| find_quat_or_rotator_prop(pkg, s, "Rotation"))
                    .unwrap_or(Quat::IDENTITY);
                let x = find_f32_prop(pkg, s, "X").unwrap_or(0.0);
                let y = find_f32_prop(pkg, s, "Y").unwrap_or(0.0);
                let z = find_f32_prop(pkg, s, "Z").unwrap_or(0.0);
                if x > 0.0 && y > 0.0 && z > 0.0 {
                    out.boxes.push(BoxElem {
                        center,
                        rotation,
                        half_extents: Vec3::new(x * 0.5, y * 0.5, z * 0.5),
                    });
                }
            }
        }
    }
    if let Some(arr) = find_array_prop(pkg, ag, "SphylElems") {
        for v in arr {
            if let Value::Struct(s) = v {
                let center = find_vec3_prop(pkg, s, "Center").unwrap_or(Vec3::ZERO);
                let rotation = find_quat_or_rotator_prop(pkg, s, "Orientation")
                    .or_else(|| find_quat_or_rotator_prop(pkg, s, "Rotation"))
                    .unwrap_or(Quat::IDENTITY);
                let radius = find_f32_prop(pkg, s, "Radius").unwrap_or(0.0);
                let length = find_f32_prop(pkg, s, "Length").unwrap_or(0.0);
                if radius > 0.0 {
                    out.capsules.push(CapsuleElem {
                        center,
                        rotation,
                        radius,
                        half_height: length.max(0.0) * 0.5,
                    });
                }
            }
        }
    }
    if let Some(arr) = find_array_prop(pkg, ag, "ConvexElems") {
        for v in arr {
            if let Value::Struct(s) = v {
                let mut vertices = Vec::new();
                if let Some(verts) = find_array_prop(pkg, s, "VertexData") {
                    for item in verts {
                        match item {
                            Value::Binary(b) | Value::Raw(b) if b.len() == 12 => {
                                if let Some(pt) = parse_vec3(b) {
                                    vertices.push(pt);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let bounds = find_prop(pkg, s, "ElemBox")
                    .and_then(|p| match &p.value {
                        Value::Binary(b) => parse_fbox(b),
                        _ => None,
                    })
                    .unwrap_or_else(|| Aabb::from_points(&vertices));
                let transform = find_struct_prop(pkg, s, "Transform")
                    .map(|t| parse_transform_props(pkg, t))
                    .unwrap_or(Transform::IDENTITY);
                out.convex_meta.push(ConvexElemMeta { vertices, bounds, transform });
            }
        }
    }
    out
}

fn parse_body_instance_filter(pkg: &Package, bi: &Props, base: CollisionFilter) -> CollisionFilter {
    let mut filter = if let Some(p) = find_prop(pkg, bi, "CollisionProfileName")
        && let Value::Name(n) = p.value
    {
        CollisionFilter::from_profile_name(&pkg.name(n))
    } else {
        base
    };

    if let Some(p) = find_prop(pkg, bi, "CollisionEnabled")
        && let Value::Enum(n) = p.value
        && let Some(en) = CollisionEnabled::from_name(&pkg.name(n))
    {
        filter.enabled = en;
    }

    if let Some(p) = find_prop(pkg, bi, "ObjectType")
        && let Value::Enum(n) = p.value
        && let Some(ch) = CollisionChannel::from_name(&pkg.name(n))
    {
        filter.object_channel = ch;
    }

    if let Some(cr) = find_struct_prop(pkg, bi, "CollisionResponses")
        && let Some(arr) = find_array_prop(pkg, cr, "ResponseArray")
    {
        for item in arr {
            if let Value::Struct(entry) = item {
                let ch_name = find_prop(pkg, entry, "Channel").and_then(|p| match p.value {
                    Value::Name(n) | Value::Enum(n) => Some(pkg.name(n)),
                    _ => None,
                });
                let resp_name = find_prop(pkg, entry, "Response").and_then(|p| match p.value {
                    Value::Enum(n) | Value::Name(n) => Some(pkg.name(n)),
                    _ => None,
                });
                if let (Some(cn), Some(rn)) = (ch_name, resp_name)
                    && let (Some(ch), Some(resp)) =
                        (CollisionChannel::from_name(&cn), CollisionResponse::from_name(&rn))
                {
                    filter.set_response(ch, resp);
                }
            }
        }
    }

    filter
}

fn parse_transform_props(pkg: &Package, props: &Props) -> Transform {
    let translation = find_vec3_prop(pkg, props, "Translation").unwrap_or(Vec3::ZERO);
    let rotation = find_quat_or_rotator_prop(pkg, props, "Rotation").unwrap_or(Quat::IDENTITY);
    let scale = find_vec3_prop(pkg, props, "Scale3D").unwrap_or(Vec3::ONE);
    Transform::new(translation, rotation, scale)
}

fn parse_component_transform(pkg: &Package, props: &Props) -> Transform {
    let translation = find_vec3_prop(pkg, props, "RelativeLocation").unwrap_or(Vec3::ZERO);
    let rotation = find_quat_or_rotator_prop(pkg, props, "RelativeRotation").unwrap_or(Quat::IDENTITY);
    let scale = find_vec3_prop(pkg, props, "RelativeScale3D").unwrap_or(Vec3::ONE);
    Transform::new(translation, rotation, scale)
}

fn find_prop<'a>(pkg: &Package, props: &'a Props, name: &str) -> Option<&'a Prop> {
    props.props.iter().find(|p| pkg.name(p.name).eq_ignore_ascii_case(name))
}

fn find_struct_prop<'a>(pkg: &Package, props: &'a Props, name: &str) -> Option<&'a Props> {
    match &find_prop(pkg, props, name)?.value {
        Value::Struct(s) => Some(s),
        _ => None,
    }
}

fn find_array_prop<'a>(pkg: &Package, props: &'a Props, name: &str) -> Option<&'a [Value]> {
    match &find_prop(pkg, props, name)?.value {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

fn find_i32_prop(pkg: &Package, props: &Props, name: &str) -> Option<i32> {
    match find_prop(pkg, props, name)?.value {
        Value::I32(v) => Some(v),
        _ => None,
    }
}

fn find_f32_prop(pkg: &Package, props: &Props, name: &str) -> Option<f32> {
    match find_prop(pkg, props, name)?.value {
        Value::F32(bits) => Some(f32::from_bits(bits)),
        _ => None,
    }
}

fn find_object_prop(pkg: &Package, props: &Props, name: &str) -> Option<PackageIndex> {
    match find_prop(pkg, props, name)?.value {
        Value::Object(i) => Some(i),
        _ => None,
    }
}

fn find_vec3_prop(pkg: &Package, props: &Props, name: &str) -> Option<Vec3> {
    match &find_prop(pkg, props, name)?.value {
        Value::Binary(b) | Value::Raw(b) => parse_vec3(b),
        _ => None,
    }
}

fn find_quat_or_rotator_prop(pkg: &Package, props: &Props, name: &str) -> Option<Quat> {
    let p = find_prop(pkg, props, name)?;
    match &p.value {
        Value::Binary(b) | Value::Raw(b) if b.len() == 16 => {
            let x = f32::from_le_bytes(b[0..4].try_into().ok()?);
            let y = f32::from_le_bytes(b[4..8].try_into().ok()?);
            let z = f32::from_le_bytes(b[8..12].try_into().ok()?);
            let w = f32::from_le_bytes(b[12..16].try_into().ok()?);
            Some(Quat::new(x, y, z, w).normalize())
        }
        Value::Binary(b) | Value::Raw(b) if b.len() == 12 => {
            let pitch = f32::from_le_bytes(b[0..4].try_into().ok()?);
            let yaw = f32::from_le_bytes(b[4..8].try_into().ok()?);
            let roll = f32::from_le_bytes(b[8..12].try_into().ok()?);
            Some(Quat::from_ue_rotator_deg(pitch, yaw, roll))
        }
        _ => None,
    }
}

fn parse_vec3(b: &[u8]) -> Option<Vec3> {
    if b.len() < 12 {
        return None;
    }
    let x = f32::from_le_bytes(b[0..4].try_into().ok()?);
    let y = f32::from_le_bytes(b[4..8].try_into().ok()?);
    let z = f32::from_le_bytes(b[8..12].try_into().ok()?);
    Some(Vec3::new(x, y, z))
}

fn parse_fbox(b: &[u8]) -> Option<Aabb> {
    if b.len() < 25 || b[24] == 0 {
        return None;
    }
    let min = parse_vec3(&b[0..12])?;
    let max = parse_vec3(&b[12..24])?;
    Some(Aabb::new(min, max))
}

fn object_ref_name(pkg: &Package, idx: PackageIndex) -> String {
    match idx {
        0 => String::new(),
        i if i < 0 => pkg
            .imports
            .get((-i - 1) as usize)
            .map(|imp| pkg.name(imp.object_name))
            .unwrap_or_default(),
        i => pkg
            .exports
            .get((i - 1) as usize)
            .map(|exp| pkg.name(exp.object_name))
            .unwrap_or_default(),
    }
}

fn resolve_asset_path(pkg: &Package, idx: PackageIndex) -> String {
    if idx < 0
        && let Some(imp) = pkg.imports.get((-idx - 1) as usize)
    {
        let obj = pkg.name(imp.object_name);
        if imp.outer < 0
            && let Some(outer) = pkg.imports.get((-imp.outer - 1) as usize)
        {
            return format!("{}.{}", pkg.name(outer.object_name), obj);
        }
        return obj;
    }
    object_ref_name(pkg, idx)
}
