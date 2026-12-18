//! Shared read-only collision geometry store (`GeometryStore`) referenced by `ShapeId` from
//! compact 48-byte `StaticBody` instances.
//!
//! Multiple static instances of the same `UStaticMesh` (e.g. 50,000 trees or rocks on TheIsland)
//! share ONE `BodyGeometry` entry (including its prebuilt triangle-mesh SAH BVH), keeping the
//! per-instance scene memory under 64 B/body (`floor-report-TheIsland.txt`: 233 MB shared geometry
//! + 30 MB static BVH vs 787 MB stock PhysX static scene).

use crate::bvh::Bvh;
use crate::channel::CollisionTraceFlag;
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::package::{BoxElem, CapsuleElem, ExtractedBodySetup, SphereElem};
use crate::physx::{PxConvexMesh, PxHeightField, PxTriangleMesh};

/// Handle into [`GeometryStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeId(pub u32);

/// Triangle mesh paired with its own shared internal SAH BVH.
#[derive(Clone, Debug)]
pub struct AcceleratedTriMesh {
    pub vertices: Vec<Vec3>,
    /// Triangles reordered into `bvh` leaf order.
    pub triangles: Vec<[u32; 3]>,
    /// Per-triangle material index (empty if all 0), reordered identically to `triangles`.
    pub materials: Vec<u16>,
    /// Original face index before BVH reordering (for deterministic `HitResult::face_index`).
    pub orig_face_index: Vec<u32>,
    pub bvh: Bvh,
    pub bounds: Aabb,
    pub double_sided: bool,
}

impl AcceleratedTriMesh {
    /// Builds an accelerated triangle mesh from a cooked PhysX 3.4 `PxTriangleMesh`, preserving
    /// PhysX's `face_remap` table so `HitResult::face_index` matches `SetHitResultFromShapeAndFaceIndex`
    /// (`0x142820910`) / `PxTriangleMesh::getTrianglesRemap()`.
    pub fn from_physx(mesh: PxTriangleMesh, double_sided: bool) -> Self {
        Self::new_with_remap(
            mesh.vertices,
            mesh.triangles,
            mesh.materials,
            mesh.face_remap,
            double_sided,
        )
    }

    pub fn new(
        vertices: Vec<Vec3>,
        triangles: Vec<[u32; 3]>,
        materials: Vec<u16>,
        double_sided: bool,
    ) -> Self {
        Self::new_with_remap(vertices, triangles, materials, Vec::new(), double_sided)
    }

    /// Builds an accelerated triangle mesh with an explicit PhysX `face_remap` table mapping each
    /// cooked internal triangle index to its source UE4 mesh face index.
    pub fn new_with_remap(
        vertices: Vec<Vec3>,
        triangles: Vec<[u32; 3]>,
        materials: Vec<u16>,
        face_remap: Vec<u32>,
        double_sided: bool,
    ) -> Self {
        let nt = triangles.len();
        if nt == 0 {
            return Self {
                vertices,
                triangles,
                materials,
                orig_face_index: Vec::new(),
                bvh: Bvh::default(),
                bounds: Aabb::EMPTY,
                double_sided,
            };
        }
        let has_mats = materials.len() == nt;
        let has_remap = face_remap.len() == nt;
        let mut records: Vec<([u32; 3], u16, u32)> = triangles
            .into_iter()
            .enumerate()
            .map(|(i, tri)| {
                let mat = if has_mats { materials[i] } else { 0 };
                let orig = if has_remap { face_remap[i] } else { i as u32 };
                (tri, mat, orig)
            })
            .collect();
        let tri_bounds: Vec<Aabb> = records
            .iter()
            .map(|(tri, _, _)| {
                let a = vertices.get(tri[0] as usize).copied().unwrap_or(Vec3::ZERO);
                let b = vertices.get(tri[1] as usize).copied().unwrap_or(Vec3::ZERO);
                let c = vertices.get(tri[2] as usize).copied().unwrap_or(Vec3::ZERO);
                Aabb::new(a.min(b).min(c), a.max(b).max(c))
            })
            .collect();

        let bvh = Bvh::build(&mut records, tri_bounds, 4);
        let bounds = bvh.root_bounds();
        let mut out_tris = Vec::with_capacity(nt);
        let mut out_mats = if has_mats { Vec::with_capacity(nt) } else { Vec::new() };
        let mut out_orig = Vec::with_capacity(nt);
        for (tri, mat, orig) in records {
            out_tris.push(tri);
            if has_mats {
                out_mats.push(mat);
            }
            out_orig.push(orig);
        }

        Self {
            vertices,
            triangles: out_tris,
            materials: out_mats,
            orig_face_index: out_orig,
            bvh,
            bounds,
            double_sided,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.vertices.len() * size_of::<Vec3>()
            + self.triangles.len() * size_of::<[u32; 3]>()
            + self.materials.len() * size_of::<u16>()
            + self.orig_face_index.len() * size_of::<u32>()
            + self.bvh.memory_bytes()
    }
}

/// Cooked or primitive convex hull with optional local transform (from `FKConvexElem::Transform`).
#[derive(Clone, Debug)]
pub struct ConvexShape {
    pub mesh: PxConvexMesh,
    pub local_transform: Transform,
    pub local_bounds: Aabb,
}

impl ConvexShape {
    pub fn new(mesh: PxConvexMesh, local_transform: Transform) -> Self {
        let local_bounds = mesh.bounds.transformed(local_transform);
        Self { mesh, local_transform, local_bounds }
    }

    /// Constructs a convex box hull directly (useful for unit tests and procedural colliders).
    pub fn from_box(half_extents: Vec3) -> Self {
        let hx = half_extents.x;
        let hy = half_extents.y;
        let hz = half_extents.z;
        let vertices = vec![
            Vec3::new(-hx, -hy, -hz),
            Vec3::new(hx, -hy, -hz),
            Vec3::new(hx, hy, -hz),
            Vec3::new(-hx, hy, -hz),
            Vec3::new(-hx, -hy, hz),
            Vec3::new(hx, -hy, hz),
            Vec3::new(hx, hy, hz),
            Vec3::new(-hx, hy, hz),
        ];
        use crate::physx::HullPolygon;
        let polygons = vec![
            HullPolygon { normal: Vec3::new(1.0, 0.0, 0.0), d: -hx, index_offset: 0, num_verts: 4, min_index: 0 },
            HullPolygon { normal: Vec3::new(-1.0, 0.0, 0.0), d: -hx, index_offset: 4, num_verts: 4, min_index: 1 },
            HullPolygon { normal: Vec3::new(0.0, 1.0, 0.0), d: -hy, index_offset: 8, num_verts: 4, min_index: 0 },
            HullPolygon { normal: Vec3::new(0.0, -1.0, 0.0), d: -hy, index_offset: 12, num_verts: 4, min_index: 2 },
            HullPolygon { normal: Vec3::new(0.0, 0.0, 1.0), d: -hz, index_offset: 16, num_verts: 4, min_index: 0 },
            HullPolygon { normal: Vec3::new(0.0, 0.0, -1.0), d: -hz, index_offset: 20, num_verts: 4, min_index: 4 },
        ];
        let indices = vec![
            1, 2, 6, 5, // +X
            0, 4, 7, 3, // -X
            3, 7, 6, 2, // +Y
            0, 1, 5, 4, // -Y
            4, 5, 6, 7, // +Z
            0, 3, 2, 1, // -Z
        ];
        let bounds = Aabb::new(-half_extents, half_extents);
        let mesh = PxConvexMesh {
            version: 13,
            vertices,
            polygons,
            indices,
            bounds,
            mass: 8.0 * hx * hy * hz,
            center_of_mass: Vec3::ZERO,
            internal_radius: hx.min(hy).min(hz),
            internal_extents: half_extents,
        };
        Self::new(mesh, Transform::IDENTITY)
    }

    pub fn memory_bytes(&self) -> usize {
        self.mesh.memory_bytes()
    }
}

/// Complete collision geometry for one `UBodySetup` (simple aggregate primitives + optional complex
/// triangle mesh, matching UE4's dual simple/complex collision representation).
#[derive(Clone, Debug)]
pub struct BodyGeometry {
    pub trace_flag: CollisionTraceFlag,
    pub spheres: Vec<SphereElem>,
    pub boxes: Vec<BoxElem>,
    pub capsules: Vec<CapsuleElem>,
    pub convexes: Vec<ConvexShape>,
    pub tri_mesh: Option<AcceleratedTriMesh>,
    pub local_bounds: Aabb,
}

impl BodyGeometry {
    pub fn from_body_setup(setup: ExtractedBodySetup) -> Self {
        let mut convexes = Vec::new();
        let mut tri_mesh = None;
        if let Some(cooked) = setup.cooked_physx {
            for (i, maybe_cvx) in cooked.convex_meshes.into_iter().enumerate() {
                if let Some(cvx) = maybe_cvx {
                    let xf = setup
                        .agg_geom
                        .convex_meta
                        .get(i)
                        .map(|m| m.transform)
                        .unwrap_or(Transform::IDENTITY);
                    convexes.push(ConvexShape::new(cvx, xf));
                }
            }
            if let Some(tm) = cooked.tri_mesh {
                tri_mesh = Some(AcceleratedTriMesh::from_physx(tm, setup.double_sided));
            }
        }
        Self::new(
            setup.trace_flag,
            setup.agg_geom.spheres,
            setup.agg_geom.boxes,
            setup.agg_geom.capsules,
            convexes,
            tri_mesh,
        )
    }

    pub fn new(
        trace_flag: CollisionTraceFlag,
        spheres: Vec<SphereElem>,
        boxes: Vec<BoxElem>,
        capsules: Vec<CapsuleElem>,
        convexes: Vec<ConvexShape>,
        tri_mesh: Option<AcceleratedTriMesh>,
    ) -> Self {
        let mut local_bounds = Aabb::EMPTY;
        for s in &spheres {
            local_bounds.grow_aabb(Aabb::from_center_extents(s.center, Vec3::splat(s.radius)));
        }
        for b in &boxes {
            let local = Aabb::new(-b.half_extents, b.half_extents);
            local_bounds.grow_aabb(local.transformed(Transform::new(b.center, b.rotation, Vec3::ONE)));
        }
        for c in &capsules {
            let up = c.rotation.rotate(Vec3::Z).abs();
            let ext = up * c.half_height + Vec3::splat(c.radius);
            local_bounds.grow_aabb(Aabb::from_center_extents(c.center, ext));
        }
        for cvx in &convexes {
            local_bounds.grow_aabb(cvx.local_bounds);
        }
        if let Some(tm) = &tri_mesh {
            local_bounds.grow_aabb(tm.bounds);
        }
        Self { trace_flag, spheres, boxes, capsules, convexes, tri_mesh, local_bounds }
    }

    #[inline]
    pub fn has_simple(&self) -> bool {
        !self.spheres.is_empty()
            || !self.boxes.is_empty()
            || !self.capsules.is_empty()
            || !self.convexes.is_empty()
    }

    #[inline]
    pub fn has_complex(&self) -> bool {
        self.tri_mesh.is_some()
    }

    /// Decides whether to test the complex triangle mesh for a query with `trace_complex`,
    /// matching UE4 `ECollisionTraceFlag` rules.
    #[inline]
    pub fn use_complex(&self, trace_complex: bool) -> bool {
        match self.trace_flag {
            CollisionTraceFlag::UseSimpleAsComplex => false,
            CollisionTraceFlag::UseComplexAsSimple => self.has_complex(),
            CollisionTraceFlag::UseDefault | CollisionTraceFlag::UseSimpleAndComplex => {
                if trace_complex {
                    self.has_complex()
                } else {
                    !self.has_simple() && self.has_complex()
                }
            }
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.spheres.len() * size_of::<SphereElem>()
            + self.boxes.len() * size_of::<BoxElem>()
            + self.capsules.len() * size_of::<CapsuleElem>()
            + self.convexes.iter().map(ConvexShape::memory_bytes).sum::<usize>()
            + self.tri_mesh.as_ref().map_or(0, AcceleratedTriMesh::memory_bytes)
    }
}

/// One shared read-only collision shape stored in [`GeometryStore`].
#[derive(Clone, Debug)]
pub enum ShapeGeometry {
    Sphere(SphereElem),
    Box(BoxElem),
    Capsule(CapsuleElem),
    Convex(ConvexShape),
    TriMesh(AcceleratedTriMesh),
    HeightField(PxHeightField),
    Body(BodyGeometry),
}

impl ShapeGeometry {
    pub fn local_bounds(&self) -> Aabb {
        match self {
            Self::Sphere(s) => Aabb::from_center_extents(s.center, Vec3::splat(s.radius)),
            Self::Box(b) => Aabb::new(-b.half_extents, b.half_extents)
                .transformed(Transform::new(b.center, b.rotation, Vec3::ONE)),
            Self::Capsule(c) => {
                let ext = c.rotation.rotate(Vec3::Z).abs() * c.half_height + Vec3::splat(c.radius);
                Aabb::from_center_extents(c.center, ext)
            }
            Self::Convex(cvx) => cvx.local_bounds,
            Self::TriMesh(tm) => tm.bounds,
            Self::HeightField(hf) => hf.local_bounds(),
            Self::Body(b) => b.local_bounds,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        match self {
            Self::Sphere(_) => size_of::<SphereElem>(),
            Self::Box(_) => size_of::<BoxElem>(),
            Self::Capsule(_) => size_of::<CapsuleElem>(),
            Self::Convex(c) => c.memory_bytes(),
            Self::TriMesh(t) => t.memory_bytes(),
            Self::HeightField(h) => h.memory_bytes(),
            Self::Body(b) => b.memory_bytes(),
        }
    }
}

/// Shared read-only store of cooked collision shapes (deduplicated across static instances).
#[derive(Clone, Debug, Default)]
pub struct GeometryStore {
    shapes: Vec<ShapeGeometry>,
}

impl GeometryStore {
    pub fn new() -> Self {
        Self { shapes: Vec::new() }
    }

    pub fn add(&mut self, shape: ShapeGeometry) -> ShapeId {
        let id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(shape);
        id
    }

    pub fn add_sphere(&mut self, radius: f32) -> ShapeId {
        self.add(ShapeGeometry::Sphere(SphereElem { center: Vec3::ZERO, radius }))
    }

    pub fn add_box(&mut self, half_extents: Vec3) -> ShapeId {
        self.add(ShapeGeometry::Box(BoxElem {
            center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            half_extents,
        }))
    }

    pub fn add_capsule(&mut self, radius: f32, half_height: f32) -> ShapeId {
        self.add(ShapeGeometry::Capsule(CapsuleElem {
            center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            radius,
            half_height,
        }))
    }

    pub fn add_convex(&mut self, convex: ConvexShape) -> ShapeId {
        self.add(ShapeGeometry::Convex(convex))
    }

    pub fn add_trimesh(&mut self, mesh: AcceleratedTriMesh) -> ShapeId {
        self.add(ShapeGeometry::TriMesh(mesh))
    }

    pub fn add_heightfield(&mut self, hf: PxHeightField) -> ShapeId {
        self.add(ShapeGeometry::HeightField(hf))
    }

    pub fn add_body_setup(&mut self, setup: ExtractedBodySetup) -> ShapeId {
        self.add(ShapeGeometry::Body(BodyGeometry::from_body_setup(setup)))
    }

    #[inline]
    pub fn get(&self, id: ShapeId) -> Option<&ShapeGeometry> {
        self.shapes.get(id.0 as usize)
    }

    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }

    /// All stored shapes in `ShapeId` order (used by the binary cache codec).
    pub(crate) fn shapes(&self) -> &[ShapeGeometry] {
        &self.shapes
    }

    /// Rebuilds a store from shapes in `ShapeId` order (used by the binary cache codec).
    pub(crate) fn from_shapes(shapes: Vec<ShapeGeometry>) -> Self {
        Self { shapes }
    }

    pub fn memory_bytes(&self) -> usize {
        self.shapes.len() * size_of::<ShapeGeometry>()
            + self.shapes.iter().map(ShapeGeometry::memory_bytes).sum::<usize>()
    }
}
