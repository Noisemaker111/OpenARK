//! Persistent water brushes and the cooked data needed to recognize a
//! submerged amphibious character independently of its AI habitat.

use ark_mods_runtime::vfs::VirtualFs;
use ark_movement::{CapsuleShape, Vec3 as MoveVec3, WaterVolumeInfo};
use ark_package::item_cdo::{find_prop, prop_bool, prop_f32, prop_i32};
use ark_package::props::{Props, Value};
use ark_package::{Export, Package, PackageIndex};
use ark_physics::geometry::ShapeGeometry;
use ark_physics::math::{Aabb, Quat, Transform, Vec3};
use ark_physics::package::{BoxElem, SphereElem};
use ark_physics::sweep::{QueryShape, sweep_shape};
use ue_archive::Reader;

#[derive(Clone, Debug, Default)]
pub(crate) struct WaterVolumes(Vec<(Aabb, WaterVolumeInfo)>);

impl WaterVolumes {
    pub(crate) fn contains(&self, volume_id: usize, point: Vec3) -> bool {
        self.0.get(volume_id).is_some_and(|(bounds, info)| contains_point(*bounds, *info, point))
    }

    pub(crate) fn trace_brush(&self, volume_id: usize, start: Vec3, end: Vec3) -> Option<f32> {
        let (bounds, info) = self.0.get(volume_id)?;
        if let Some((center, radius, _)) = info.sphere {
            return ark_physics::intersect::ray_sphere(start, end - start, 1.0, super::to_phys(center), radius)
                .map(|hit| hit.t);
        }
        ark_physics::intersect::ray_aabb_local(
            start - bounds.center(),
            end - start,
            1.0,
            (bounds.max - bounds.min) * 0.5,
        ).map(|hit| hit.t)
    }

    pub(crate) fn sweep_brush(&self, volume_id: usize, start: Vec3, end: Vec3, capsule: CapsuleShape) -> Option<Vec3> {
        let (bounds, info) = self.0.get(volume_id)?;
        let shape = if let Some((center, radius, _)) = info.sphere {
            ShapeGeometry::Sphere(SphereElem { center: super::to_phys(center), radius })
        } else {
            ShapeGeometry::Box(BoxElem {
                center: bounds.center(),
                half_extents: (bounds.max - bounds.min) * 0.5,
                rotation: Quat::IDENTITY,
            })
        };
        let query = QueryShape::Capsule {
            radius: capsule.radius,
            half_height: capsule.hemisphere_offset(),
            rotation: Quat::IDENTITY,
        };
        let delta = end - start;
        sweep_shape(query, start, delta, 1.0, &shape, Transform::IDENTITY, false)
            .map(|hit| hit.impact_point)
    }

    pub(crate) fn underlying(&self, volume_id: usize, point: Vec3) -> Option<WaterVolumeInfo> {
        self.0.iter()
            .filter(|(bounds, info)| info.volume_id != volume_id && info.priority > -1
                && contains_point(*bounds, *info, point))
            .map(|(_, info)| *info)
            .max_by_key(|info| info.priority)
    }

    pub(crate) fn first_ray_hit(&self, start: Vec3, end: Vec3, blocking_time: f32) -> Option<(Vec3, usize)> {
        if start == end {
            return None;
        }
        (0..self.0.len())
            .filter_map(|id| {
                let time = self.trace_brush(id, start, end)?;
                (time <= blocking_time).then_some((time, id))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(time, id)| (start + (end - start) * time, id))
    }

    // A movement query asks which volume contains the capsule centre.
    // IsSubmerged additionally applies its own immersion threshold.
    pub(crate) fn at(&self, point: Vec3) -> Option<WaterVolumeInfo> {
        self.0.iter()
            .filter(|(bounds, info)| contains_point(*bounds, *info, point))
            .map(|(_, info)| *info)
            .max_by_key(|w| w.priority)
    }

    /// `APhysicsVolume::IsOverlapInVolume` (0x142622850) accepts a
    /// touching capsule in a bPhysicsOnContact brush.
    pub(crate) fn at_capsule(&self, point: Vec3, capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
        if capsule.radius == 0.0 && capsule.half_height == 0.0 {
            return self.at(point);
        }
        self.0.iter()
            .filter(|(bounds, info)| contains_point(*bounds, *info, point)
                || (info.physics_on_contact && overlaps_capsule(*bounds, *info, point, capsule)))
            .map(|(_, info)| *info)
            .max_by_key(|info| info.priority)
    }

    pub(crate) fn load(vfs: &VirtualFs, map: &str) -> Self {
        let mut boxes = Vec::new();
        for prefix in super::map_content_prefixes(map) {
            let path = format!("{prefix}PersistentGameplaySublevel.umap");
            let Ok(bytes) = vfs.read_bytes(&path) else { continue };
            let Ok(pkg) = Package::read(&bytes) else { continue };
            for (i, actor) in pkg.exports.iter().enumerate() {
                let class = pkg.class_of(actor);
                if matches!(class.as_str(), "PhysicsVolume" | "SpherePhysicsVolume")
                    && let Some(props) = properties(&pkg, &bytes, actor)
                    && find_prop(&pkg, &props, "bWaterVolume").and_then(prop_bool) == Some(true)
                {
                    let sphere = if class == "SpherePhysicsVolume" { water_sphere(&pkg, &bytes, &props) } else { None };
                    let bounds = if let Some((center, radius, _)) = sphere {
                        let center = super::to_phys(center);
                        let extent = Vec3::splat(radius);
                        Some(Aabb::new(center - extent, center + extent))
                    } else {
                        water_box(&pkg, &bytes, i as PackageIndex + 1, &props)
                    };
                    let Some(bounds) = bounds else { continue };
                    let defaults = WaterVolumeInfo::default();
                    let read = |field| find_prop(&pkg, &props, field)
                        .and_then(prop_f32)
                        .filter(|v| v.is_finite());
                    let flag = |field| find_prop(&pkg, &props, field).and_then(prop_bool).unwrap_or(false);
                    let info = WaterVolumeInfo {
                        volume_id: boxes.len(),
                        surface_z: bounds.max.z,
                        fluid_friction: read("FluidFriction").unwrap_or(defaults.fluid_friction),
                        terminal_velocity: read("TerminalVelocity").unwrap_or(defaults.terminal_velocity),
                        priority: find_prop(&pkg, &props, "Priority").and_then(prop_i32).unwrap_or(defaults.priority),
                        dynamic_water_volume: flag("bDynamicWaterVolume"),
                        passthrough_immersion_depth: flag("bPassthroughImmersionDepth"),
                        physics_on_contact: flag("bPhysicsOnContact"),
                        prevent_water_submersion: flag("bPreventWaterSubmersion"),
                        sphere,
                    };
                    boxes.push((bounds, info));
                }
            }
        }
        Self(boxes)
    }

    // APrimalCharacter::IsSubmerged (004d8dc9..004d8e5e) compares
    // ImmersionDepth strictly against WaterSubmergedDepthThreshold.
    // Only handle the vertical trace inside one box. Do not infer contact
    // at the sides, below the bottom, or outside a bPhysicsOnContact brush.
    pub(crate) fn submerged(&self, location: [f32; 3], profile: SwimProfile) -> bool {
        let point = Vec3::from_array(location);
        let bottom = point.z - profile.half_height;
        self.0.iter().any(|(b, _)| {
            b.contains_point(point)
                && bottom >= b.min.z
                && ((b.max.z - bottom) / (2. * profile.half_height)).min(1.) > profile.threshold
        })
    }
}

fn contains_point(bounds: Aabb, info: WaterVolumeInfo, point: Vec3) -> bool {
    if let Some((center, radius, _)) = info.sphere {
        (point - super::to_phys(center)).len_sq() <= radius * radius
    } else {
        bounds.contains_point(point)
    }
}

fn overlaps_capsule(bounds: Aabb, info: WaterVolumeInfo, point: Vec3, capsule: CapsuleShape) -> bool {
    let segment_half = capsule.hemisphere_offset();
    if let Some((center, radius, _)) = info.sphere {
        let mut separation = super::to_phys(center) - point;
        separation.z = (separation.z.abs() - segment_half).max(0.0);
        let radius_sum = radius + capsule.radius;
        separation.len_sq() <= radius_sum * radius_sum
    } else {
        let x = (bounds.min.x - point.x).max(point.x - bounds.max.x).max(0.0);
        let y = (bounds.min.y - point.y).max(point.y - bounds.max.y).max(0.0);
        let z = (bounds.min.z - (point.z + segment_half))
            .max(point.z - segment_half - bounds.max.z).max(0.0);
        Vec3::new(x, y, z).len_sq() <= capsule.radius * capsule.radius
    }
}

fn water_sphere(pkg: &Package, bytes: &[u8], props: &Props) -> Option<(MoveVec3, f32, f32)> {
    let volume_radius = prop_f32(find_prop(pkg, props, "SphereVolumeRadius")?)?;
    let component = pkg.exports.get((object(pkg, props, "SphereComponent")? - 1) as usize)?;
    let component_props = properties(pkg, bytes, component)?;
    let radius = prop_f32(find_prop(pkg, &component_props, "SphereRadius")?)?;
    let center = translation(pkg, structure(pkg, &component_props, "ComponentToWorld")?)?;
    Some((super::from_phys(center), radius, volume_radius))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SwimProfile {
    half_height: f32,
    threshold: f32,
}

impl SwimProfile {
    // Only opt in when the character itself supplies both the threshold and
    // capsule. Leave custom character modes and unsupported shapes alone.
    pub(crate) fn read(pkg: &Package, bytes: &[u8], props: &Props) -> Option<Self> {
        let field = |name| find_prop(pkg, props, name);
        if !prop_bool(field("bIsAmphibious")?)?
            || field("bCanIgnoreWater").and_then(prop_bool) == Some(true)
            || field("bAllowFullSubmergedCheck").and_then(prop_bool) == Some(false)
            || field("SubmergedWaterMovementMode").is_some()
            || field("UnSubmergedWaterMovementMode").is_some()
        {
            return None;
        }
        let threshold = prop_f32(field("WaterSubmergedDepthThreshold")?)?;
        let id = object(pkg, props, "CapsuleComponent")?;
        let capsule = pkg.exports.get((id - 1) as usize)?;
        if pkg.class_of(capsule) != "CapsuleComponent" {
            return None;
        }
        let fields = properties(pkg, bytes, capsule)?;
        let half_height = prop_f32(find_prop(pkg, &fields, "CapsuleHalfHeight")?)?;
        (half_height.is_finite() && half_height > 0. && (0.0..=1.0).contains(&threshold))
            .then_some(Self { half_height, threshold })
    }
}

fn properties(pkg: &Package, bytes: &[u8], export: &Export) -> Option<Props> {
    let data = pkg.export_data(bytes, export).ok()?;
    pkg.read_body(data, export.class, export.object_flags).ok()?.props
}

fn object(pkg: &Package, props: &Props, name: &str) -> Option<PackageIndex> {
    let Value::Object(index) = find_prop(pkg, props, name)?.value else {
        return None;
    };
    (index > 0).then_some(index)
}

fn structure<'a>(pkg: &Package, props: &'a Props, name: &str) -> Option<&'a Props> {
    let Value::Struct(fields) = &find_prop(pkg, props, name)?.value else {
        return None;
    };
    Some(fields)
}

fn water_box(pkg: &Package, bytes: &[u8], id: PackageIndex, props: &Props) -> Option<Aabb> {
    let brush_id = object(pkg, props, "BrushComponent")?;
    let brush = pkg.exports.get((brush_id - 1) as usize)?;
    if brush.outer != id || pkg.class_of(brush) != "BrushComponent" {
        return None;
    }
    let brush = properties(pkg, bytes, brush)?;
    let origin = translation(pkg, structure(pkg, &brush, "ComponentToWorld")?)?;
    let setup_id = object(pkg, &brush, "BrushBodySetup")?;
    let setup = pkg.exports.get((setup_id - 1) as usize)?;
    if setup.outer != brush_id || pkg.class_of(setup) != "BodySetup" {
        return None;
    }
    let setup = properties(pkg, bytes, setup)?;
    let geometry = structure(pkg, &setup, "AggGeom")?;
    let Value::Array(elements) = &find_prop(pkg, geometry, "ConvexElems")?.value else {
        return None;
    };

    let [Value::Struct(element)] = elements.as_slice() else {
        return None;
    };
    let offset = translation(pkg, structure(pkg, element, "Transform")?)?;
    let Value::Array(vertices) = &find_prop(pkg, element, "VertexData")?.value else {
        return None;
    };
    let mut points = [Vec3::ZERO; 8];
    if vertices.len() != points.len() {
        return None;
    }
    for (point, vertex) in points.iter_mut().zip(vertices) {
        *point = Vec3::from_array(floats(vertex)?);
    }
    let bounds = exact_box(&points)?;
    let min = origin + offset + bounds.min;
    let max = origin + offset + bounds.max;
    (min.is_finite() && max.is_finite()).then_some(Aabb::new(min, max))
}

fn floats<const N: usize>(value: &Value) -> Option<[f32; N]> {
    let (Value::Binary(bytes) | Value::Raw(bytes)) = value else {
        return None;
    };
    if bytes.len() != N * 4 {
        return None;
    }
    let mut reader = Reader::new(bytes);
    let mut values = [0.; N];
    for value in &mut values {
        *value = reader.f32().ok()?;
    }
    Some(values)
}

// FTransform omits default members. Reject rotated or scaled brushes instead
// of treating their local-space bounds as world-space water.
fn translation(pkg: &Package, transform: &Props) -> Option<Vec3> {
    if let Some(p) = find_prop(pkg, transform, "Rotation")
        && floats(&p.value)? != [0., 0., 0., 1.]
    {
        return None;
    }
    if let Some(p) = find_prop(pkg, transform, "Scale3D")
        && floats(&p.value)? != [1.; 3]
    {
        return None;
    }
    match find_prop(pkg, transform, "Translation") {
        Some(p) => Some(Vec3::from_array(floats(&p.value)?)),
        None => Some(Vec3::ZERO),
    }
}

// An ElemBox alone proves nothing about the interior of a convex hull.
fn exact_box(points: &[Vec3; 8]) -> Option<Aabb> {
    let bounds = Aabb::from_points(points);
    let (lo, hi) = (bounds.min, bounds.max);
    if !lo.is_finite() || !hi.is_finite() || lo.x >= hi.x || lo.y >= hi.y || lo.z >= hi.z {
        return None;
    }
    for x in [lo.x, hi.x] {
        for y in [lo.y, hi.y] {
            for z in [lo.z, hi.z] {
                if !points.contains(&Vec3::new(x, y, z)) {
                    return None;
                }
            }
        }
    }
    Some(bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_mods_runtime::vfs::{VfsLayer, VfsSource};

    #[test]
    fn movement_reads_the_highest_priority_containing_volume() {
        let deep = WaterVolumeInfo { priority: 2, surface_z: 60., fluid_friction: 0.95, ..Default::default() };
        let shallow = WaterVolumeInfo { surface_z: 100., ..Default::default() };
        let water = WaterVolumes(vec![
            (Aabb::new(Vec3::ZERO, Vec3::splat(60.)), deep),
            (Aabb::new(Vec3::ZERO, Vec3::splat(100.)), shallow),
        ]);
        assert_eq!(water.at(Vec3::splat(50.)).unwrap().fluid_friction, 0.95);
        assert_eq!(water.at(Vec3::splat(80.)).unwrap().surface_z, 100.);
        assert!(water.at(Vec3::splat(110.)).is_none());
    }

    #[test]
    fn immersion_requires_the_cooked_threshold_and_local_brush() {
        let pool = WaterVolumes(vec![(Aabb::new(Vec3::ZERO, Vec3::splat(100.)), Default::default())]);
        let profile = SwimProfile {
            half_height: 10.,
            threshold: 0.75,
        };
        assert!(!pool.submerged([50., 50., 95.], profile)); // exactly 75%
        assert!(pool.submerged([50., 50., 94.], profile));
        assert!(!pool.submerged([101., 50., 94.], profile));
        assert!(!pool.submerged([50., 50., -1.], profile));
        assert!(!pool.submerged([50., 50., 101.], profile));
        assert!(!WaterVolumes::default().submerged([50., 50., 94.], profile));
    }

    #[test]
    fn convex_bounds_are_insufficient() {
        let mut corners = [
            Vec3::ZERO,
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::X + Vec3::Y,
            Vec3::X + Vec3::Z,
            Vec3::Y + Vec3::Z,
            Vec3::ONE,
        ];
        assert!(exact_box(&corners).is_some());
        corners[7] = Vec3::splat(0.75);
        assert!(exact_box(&corners).is_none());
        corners[7] = corners[0];
        assert!(exact_box(&corners).is_none());
        assert!(exact_box(&[Vec3::ZERO; 8]).is_none());
    }

    #[test]
    #[ignore = "set OPENARK_ISLAND_CONTENT to the installed ShooterGame/Content directory"]
    fn island_restored_creatures() {
        let content = std::path::PathBuf::from(std::env::var_os("OPENARK_ISLAND_CONTENT").unwrap());
        let bytes = std::fs::read(content.join("PrimalEarth/Dinos/Beaver/Beaver_Character_BP.uasset")).unwrap();
        let pkg = Package::read(&bytes).unwrap();
        let cdo = pkg
            .exports
            .iter()
            .find(|e| pkg.name(e.object_name) == "Default__Beaver_Character_BP_C")
            .unwrap();
        let profile = SwimProfile::read(&pkg, &bytes, &properties(&pkg, &bytes, cdo).unwrap()).unwrap();
        assert_eq!((profile.half_height, profile.threshold), (110., 0.36));
        let path = content
            .parent()
            .unwrap()
            .join("SeekFreeContent/Maps/TheIslandSubMaps/PersistentGameplaySublevel.umap");
        let size = path.metadata().unwrap().len();
        let mut vfs = VirtualFs::new();
        let package = "/Game/Maps/TheIslandSubMaps/PersistentGameplaySublevel.umap";
        vfs.insert(package, VfsLayer::SeekFreeContent, VfsSource::Disk(path), size);
        let water = WaterVolumes::load(&vfs, "TheIsland");
        let entry = Vec3::new(67154., 252500., -14509.);
        let volume = water.at(entry).expect("the joined pawn entered the ocean here");
        assert_eq!(volume.fluid_friction, 0.95);
        let surface = volume.surface_z;
        let threshold = surface - (2.0 * 0.8 - 1.0) * 86.0;
        assert!((threshold - entry.z).abs() < 1., "surface {surface}");
        assert!(water.at(Vec3::new(65086.9,250136.8,-14023.1)).is_none());
        let beaver = [71899.6, 258867., -14727.8];
        assert!(water.submerged(beaver, profile));
        assert!(water.submerged([72016.5, 259564.3, -14645.6], profile));
        assert!(!water.submerged([63562.2, 260752., -14025.4], profile)); // dry turtle
        let bytes = vfs.read_bytes(package).unwrap();
        let pkg = Package::read(&bytes).unwrap();
        let (index, actor) = pkg
            .exports
            .iter()
            .enumerate()
            .find(|(_, e)| pkg.name(e.object_name) == "PhysicsVolume_2")
            .unwrap();
        let props = properties(&pkg, &bytes, actor).unwrap();
        assert_eq!(
            find_prop(&pkg, &props, "bPhysicsOnContact").and_then(prop_bool),
            Some(true)
        );
        let bounds = water_box(&pkg, &bytes, index as i32 + 1, &props).unwrap();
        let pool = WaterVolumes(vec![(bounds, Default::default())]);
        assert!(pool.submerged(beaver, profile));
        assert!(pool.submerged([72016.5, 259564.3, -14645.6], profile));
        // The adjacent brush covers the far side of this edge.
        let adjacent = [bounds.max.x + 1., beaver[1], beaver[2]];
        assert!(!pool.submerged(adjacent, profile));
        assert!(water.submerged(adjacent, profile));
        let east = water.0.iter().map(|(b, _)| b.max.x).reduce(f32::max).unwrap();
        assert!(!water.submerged([east + 1., beaver[1], beaver[2]], profile));
        assert!(!WaterVolumes::load(&vfs, "OtherMap").submerged(beaver, profile));
        vfs.insert(package, VfsLayer::BaseContent, VfsSource::Memory(Vec::new().into()), 0);
        assert!(!WaterVolumes::load(&vfs, "TheIsland").submerged(beaver, profile));
    }
}
