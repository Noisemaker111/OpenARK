//! Module 5 of the 1:1 native Rust ASE server (`games/evolved/ark-physics`):
//! cooked UE 4.5 / PhysX 3.4 collision decoder (`UBodySetup`, `PxConvexMesh`, `PxTriangleMesh`,
//! `ULandscapeHeightfieldCollisionComponent` / `PxHeightField`, `UInstancedStaticMeshComponent`),
//! compact `<= 64 B/body` binned-SAH static BVH scene (30 MB floor on TheIsland vs 787 MB stock
//! PhysX static scene), and exact raycast / capsule-sphere-box sweep / overlap queries matching
//! UE 4.5 `ECollisionChannel` filtering.

pub mod bvh;
pub mod cache;
pub mod channel;
pub mod geometry;
pub mod intersect;
pub mod math;
pub mod package;
pub mod physx;
pub mod scene;
pub mod structure;
pub mod sweep;

pub use cache::{STATIC_SCENE_CACHE_MAGIC, STATIC_SCENE_CACHE_VERSION};
pub use channel::{
    CollisionChannel, CollisionEnabled, CollisionFilter, CollisionResponse, CollisionTraceFlag,
    QueryFilter,
};
pub use geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, GeometryStore, ShapeGeometry, ShapeId};
pub use math::{Aabb, Quat, Transform, Vec3};
pub use package::{
    AggregateGeom, BoxElem, CapsuleElem, ConvexElemMeta, ExtractedBodySetup, ExtractedHeightfield,
    InstancedMeshGroup, PackageCollision, SphereElem, StaticMeshPlacement, extract_package_collision,
};
pub use physx::{
    HEIGHTFIELD_MATERIAL_HOLE, HeightFieldSample, HullPolygon, PhysXFormatData, PxConvexMesh,
    PxHeightField, PxTriangleMesh, UE4_LANDSCAPE_ZSCALE,
};
pub use scene::{HitResult, OverlapResult, SceneMemoryStats, StaticBody, StaticScene, StaticSceneBuilder};
pub use structure::{
    ResolvedStructure, ResolvedStructureComponent, StructureResolver, resolve_structure_collision,
};
pub use sweep::QueryShape;

#[cfg(test)]
mod tests;
