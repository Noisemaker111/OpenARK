//! Resolve ordinary spatialized structures from their cooked construction
//! script. A mesh's bounds, or another sphere on the actor, cannot stand in
//! for the component AActor registers in the network octree.
use crate::cdo_compiler::CompiledPackageFacts;
use crate::item_cdo::{find_prop, pkg_obj_name, prop_bool, prop_f32, prop_text};
use ark_package::{
    Package,
    props::{Props, RF_CLASS_DEFAULT_OBJECT, Value},
};
use ark_physics::math::{Quat, Vec3};
use ark_server_net::{bitstream::Vec3 as NetVec3, relevancy::StasisBounds};
use ark_world::{World, store::ObjectId};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PackageSpatial {
    root_scale: Option<Vec3>,
    radius: Option<f32>,
    radius_override: Option<f32>,
    multiplier: Option<f32>,
    unsupported: bool,
}

// Only model the ordinary awake APrimalStructure path. Custom relevancy,
// attachments and dormant actors need their own network rules.
const FLAGS: &[(&str, bool)] = &[
    ("bUseNetworkSpatialization", true),
    ("bAutoStasis", true),
    ("bNetworkSpatializationForceRelevancyCheck", false),
    ("bStasisComponentRadiusForceDistanceCheck", false),
    ("bAlwaysRelevant", false),
    ("bOnlyRelevantToOwner", false),
    ("bNetUseOwnerRelevancy", false),
];

fn transformed(pkg: &Package, props: &Props) -> bool {
    ["RelativeLocation", "RelativeRotation", "BoundsScale"]
        .iter()
        .any(|name| find_prop(pkg, props, name).is_some())
}

impl PackageSpatial {
    pub fn read(pkg: &Package, bytes: &[u8]) -> Self {
        Self::parse(pkg, bytes).unwrap_or(Self {
            unsupported: true,
            ..Default::default()
        })
    }

    fn parse(pkg: &Package, bytes: &[u8]) -> Option<Self> {
        let body = |e: &ark_package::Export| {
            let data = pkg.export_data(bytes, e).ok()?;
            pkg.read_body(data, e.class, e.object_flags).ok()?.props
        };
        let mut out = Self::default();
        let mut cdo = false;
        for e in &pkg.exports {
            if e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0 {
                let props = body(e)?;
                if cdo
                    || find_prop(pkg, &props, "NetDormancy").is_some()
                    || find_prop(pkg, &props, "NetworkSpatializationParent").is_some()
                    || find_prop(pkg, &props, "StasisCheckComponent").is_some()
                {
                    return None;
                }
                cdo = true;
                for &(name, expected) in FLAGS {
                    if let Some(p) = find_prop(pkg, &props, name)
                        && prop_bool(p) != Some(expected)
                    {
                        return None;
                    }
                }
                if let Some(p) = find_prop(pkg, &props, "OverrideStasisComponentRadius") {
                    out.radius_override = Some(prop_f32(p)?);
                }
                if let Some(p) = find_prop(pkg, &props, "NetworkAndStasisRangeMultiplier") {
                    out.multiplier = Some(prop_f32(p)?);
                }
            } else if pkg.name(e.object_name) == "SceneRoot" {
                let root = body(e)?;
                if transformed(pkg, &root) {
                    return None;
                }
                if find_prop(pkg, &root, "RelativeScale3D").is_some() {
                    out.root_scale = Some(ark_physics::package::find_vec3_prop(pkg, &root, "RelativeScale3D")?);
                }
            } else if pkg_obj_name(pkg, e.class).as_deref() == Some("SCS_Node") {
                let node = body(e)?;
                if prop_text(pkg, find_prop(pkg, &node, "VariableName")?)? != "StasisComponent" {
                    continue;
                }
                if out.radius.is_some()
                    || prop_text(pkg, find_prop(pkg, &node, "ParentComponentOrVariableName")?)? != "SceneRoot"
                {
                    return None;
                }
                let Value::Object(index) = find_prop(pkg, &node, "ComponentTemplate")?.value else {
                    return None;
                };
                let template = pkg.exports.get(usize::try_from(index).ok()?.checked_sub(1)?)?;
                if pkg_obj_name(pkg, template.class)? != "SphereComponent" {
                    return None;
                }
                let props = body(template)?;
                if transformed(pkg, &props) || find_prop(pkg, &props, "RelativeScale3D").is_some() {
                    return None;
                }
                out.radius = Some(prop_f32(find_prop(pkg, &props, "SphereRadius")?)?);
            }
        }
        cdo.then_some(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sphere {
    scale: Vec3,
    radius: f32,
    radius_override: f32,
    multiplier: f32,
}

impl Sphere {
    pub fn resolve(chain: &[(String, CompiledPackageFacts)], native: Option<&str>) -> Option<Self> {
        // APrimalStructureItemContainer calls APrimalStructure's constructor
        // and inherits its spatial flags. Other native branches are unverified.
        if !matches!(native, Some("primalstructure" | "primalstructureitemcontainer"))
            || chain.iter().any(|(_, f)| f.spatial.unsupported)
        {
            return None;
        }
        let mut radii = chain.iter().filter_map(|(_, f)| f.spatial.radius);
        let radius = radii.next()?;
        if radii.next().is_some() {
            return None;
        }
        Some(Self {
            scale: chain
                .iter()
                .find_map(|(_, f)| f.spatial.root_scale)
                .unwrap_or(Vec3::ONE),
            radius,
            radius_override: chain.iter().find_map(|(_, f)| f.spatial.radius_override).unwrap_or(0.0),
            multiplier: chain.iter().find_map(|(_, f)| f.spatial.multiplier).unwrap_or(0.0),
        })
    }

    fn bounds(self, loc: [f32; 6]) -> Option<StasisBounds> {
        let r = if self.radius_override > 0.0 {
            self.radius_override
        } else {
            self.radius
        };
        if !r.is_finite() || r <= 0.0 || !self.multiplier.is_finite() {
            return None;
        }
        // USphereComponent::CalcBounds -> FBoxSphereBounds::TransformBy.
        let q = Quat::from_ue_rotator_deg(loc[3], loc[4], loc[5]);
        let e = q.rotate(Vec3::new(r * self.scale.x, 0.0, 0.0)).abs()
            + q.rotate(Vec3::new(0.0, r * self.scale.y, 0.0)).abs()
            + q.rotate(Vec3::new(0.0, 0.0, r * self.scale.z)).abs();
        if ![e.x, e.y, e.z].iter().all(|n| n.is_finite()) {
            return None;
        }
        Some(StasisBounds {
            extent: NetVec3::new(e.x, e.y, e.z),
            range_multiplier: self.multiplier,
        })
    }
}

#[derive(Default)]
pub(crate) struct StructureBounds {
    pub actors: HashMap<ObjectId, StasisBounds>,
    pub max_extent: f32,
}

impl StructureBounds {
    pub fn register(&mut self, world: &World, id: ObjectId, sphere: Option<Sphere>) {
        self.actors.remove(&id);
        let Some(mut sphere) = sphere else {
            return;
        };
        let objects = world.objects();
        let names = world.names();
        if FLAGS
            .iter()
            .any(|&(name, expected)| objects.get_bool(id, names, name).is_some_and(|v| v != expected))
            || objects.find_property(id, names, "NetDormancy", 0).is_some()
            || objects
                .find_property(id, names, "NetworkSpatializationParent", 0)
                .is_some()
        {
            return;
        }
        if let Some(r) = objects.get_f32(id, names, "OverrideStasisComponentRadius") {
            sphere.radius_override = r;
        }
        if let Some(m) = objects.get_f32(id, names, "NetworkAndStasisRangeMultiplier") {
            sphere.multiplier = m;
        }
        if let Some(bounds) = objects.location_of(id).and_then(|loc| sphere.bounds(loc)) {
            let e = bounds.extent;
            self.max_extent = self.max_extent.max(e.x).max(e.y).max(e.z);
            self.actors.insert(id, bounds);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_radius_replaces_the_template_without_changing_other_instances() {
        let mut world = World::new();
        let a = world.spawn_actor("Box_C", [0.; 6]);
        let b = world.spawn_actor("Box_C", [0.; 6]);
        assert!(world.set_prop_f32(a, "OverrideStasisComponentRadius", 150.0));
        let sphere = Some(Sphere {
            scale: Vec3::ONE,
            radius: 16.,
            radius_override: 0.,
            multiplier: 0.,
        });
        let mut cache = StructureBounds::default();
        cache.register(&world, a, sphere);
        cache.register(&world, b, sphere);
        assert_eq!(cache.actors[&a].extent.y, 150.);
        assert_eq!(cache.actors[&b].extent.y, 16.);
        assert_eq!(cache.max_extent, 150.);
    }

    #[test]
    fn spatial_requires_complete_chain_and_honors_child_radius_and_rotation() {
        let mut base = CompiledPackageFacts::default();
        base.spatial.radius = Some(16.0);
        base.spatial.radius_override = Some(30.0);
        let mut child = CompiledPackageFacts::default();
        child.spatial.radius_override = Some(20.0);
        let mut chain = [("child".into(), child), ("base".into(), base)];
        assert!(Sphere::resolve(&chain, Some("unknown")).is_none());
        let sphere = Sphere::resolve(&chain, Some("primalstructure")).unwrap();
        let b = sphere.bounds([0., 0., 0., 0., 45., 0.]).unwrap();
        assert!((b.extent.y - 20.0 * 2.0f32.sqrt()).abs() < 0.001);
        assert!((b.extent.z - 20.0).abs() < 0.001);
        chain[0].1.spatial.radius_override = Some(0.0);
        assert_eq!(
            Sphere::resolve(&chain, Some("primalstructure"))
                .unwrap()
                .bounds([0.; 6])
                .unwrap()
                .extent
                .x,
            16.
        );
        chain[0].1.spatial.root_scale = Some(Vec3::new(2., 3., 4.));
        let scaled = Sphere::resolve(&chain, Some("primalstructureitemcontainer")).unwrap();
        assert_eq!(scaled.bounds([0.; 6]).unwrap().extent, NetVec3::new(32., 48., 64.));
        chain[0].1.spatial.unsupported = true;
        assert!(Sphere::resolve(&chain, Some("primalstructure")).is_none());
    }
}
