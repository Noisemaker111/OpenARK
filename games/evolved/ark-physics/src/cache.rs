//! Lossless deterministic binary codec for [`StaticScene`] (+ [`GeometryStore`], [`Bvh`]).
//!
//! Layout is little-endian, count-prefixed, and written in scene order (no hash-map iteration),
//! so encode -> decode is byte-identical and every query (raycast, capsule sweep/overlap)
//! reproduces the original scene exactly. Floats are stored as raw `to_bits`/`from_bits`.
//! Zero external dependencies (std `Read`/`Write` only).

use std::io::{self, Read, Write};

use crate::bvh::{Bvh, BvhNode};
use crate::channel::{CollisionChannel, CollisionEnabled, CollisionFilter, CollisionTraceFlag};
use crate::geometry::{AcceleratedTriMesh, BodyGeometry, ConvexShape, GeometryStore, ShapeGeometry};
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::package::{BoxElem, CapsuleElem, SphereElem};
use crate::physx::{HeightFieldSample, HullPolygon, PxConvexMesh, PxHeightField};
use crate::scene::{StaticBody, StaticScene};

/// Magic identifying an `ark-physics` scene cache stream.
pub const STATIC_SCENE_CACHE_MAGIC: &[u8; 8] = b"OAPHYS01";
/// Current [`StaticScene`] cache stream version.
pub const STATIC_SCENE_CACHE_VERSION: u32 = 1;

const MAX_COUNT: u32 = 1 << 28;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn w_u8<W: Write>(w: &mut W, v: u8) -> io::Result<()> {
    w.write_all(&[v])
}
fn w_u16<W: Write>(w: &mut W, v: u16) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_i16<W: Write>(w: &mut W, v: i16) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_u32<W: Write>(w: &mut W, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_f32<W: Write>(w: &mut W, v: f32) -> io::Result<()> {
    w.write_all(&v.to_bits().to_le_bytes())
}
fn w_vec3<W: Write>(w: &mut W, v: Vec3) -> io::Result<()> {
    let mut b = [0u8; 12];
    b[0..4].copy_from_slice(&v.x.to_bits().to_le_bytes());
    b[4..8].copy_from_slice(&v.y.to_bits().to_le_bytes());
    b[8..12].copy_from_slice(&v.z.to_bits().to_le_bytes());
    w.write_all(&b)
}
fn w_quat<W: Write>(w: &mut W, q: Quat) -> io::Result<()> {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&q.x.to_bits().to_le_bytes());
    b[4..8].copy_from_slice(&q.y.to_bits().to_le_bytes());
    b[8..12].copy_from_slice(&q.z.to_bits().to_le_bytes());
    b[12..16].copy_from_slice(&q.w.to_bits().to_le_bytes());
    w.write_all(&b)
}
fn w_aabb<W: Write>(w: &mut W, a: Aabb) -> io::Result<()> {
    w_vec3(w, a.min)?;
    w_vec3(w, a.max)
}
fn w_transform<W: Write>(w: &mut W, t: Transform) -> io::Result<()> {
    w_vec3(w, t.translation)?;
    w_quat(w, t.rotation)?;
    w_vec3(w, t.scale)
}
fn w_count<W: Write>(w: &mut W, n: usize) -> io::Result<()> {
    let v = u32::try_from(n).map_err(|_| invalid("count exceeds u32"))?;
    w_u32(w, v)
}

struct Rd<R: Read> {
    r: R,
}
impl<R: Read> Rd<R> {
    // Millions of fixed-width fields per map. Only variable-length data
    // that outlives the reader needs an owned buffer.
    fn fixed<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0; N];
        self.r.read_exact(&mut b)?;
        Ok(b)
    }
    fn bytes(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.r.read_exact(&mut b)?;
        Ok(b)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }
    fn i16(&mut self) -> io::Result<i16> {
        Ok(i16::from_le_bytes(self.fixed()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn vec3(&mut self) -> io::Result<Vec3> {
        let b = self.fixed::<12>()?;
        Ok(Vec3::new(
            f32::from_bits(u32::from_le_bytes(b[0..4].try_into().expect("4B"))),
            f32::from_bits(u32::from_le_bytes(b[4..8].try_into().expect("4B"))),
            f32::from_bits(u32::from_le_bytes(b[8..12].try_into().expect("4B"))),
        ))
    }
    fn quat(&mut self) -> io::Result<Quat> {
        Ok(Quat::new(self.f32()?, self.f32()?, self.f32()?, self.f32()?))
    }
    fn aabb(&mut self) -> io::Result<Aabb> {
        let min = self.vec3()?;
        let max = self.vec3()?;
        Ok(Aabb::new(min, max))
    }
    fn transform(&mut self) -> io::Result<Transform> {
        let translation = self.vec3()?;
        let rotation = self.quat()?;
        let scale = self.vec3()?;
        Ok(Transform::new(translation, rotation, scale))
    }
    fn count(&mut self) -> io::Result<usize> {
        let n = self.u32()?;
        if n > MAX_COUNT {
            return Err(invalid("count exceeds sanity cap"));
        }
        Ok(n as usize)
    }
    fn bool(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("invalid bool tag")),
        }
    }
}

fn trace_flag_to_u8(f: CollisionTraceFlag) -> u8 {
    f as u8
}
fn trace_flag_from_u8(v: u8) -> io::Result<CollisionTraceFlag> {
    Ok(match v {
        0 => CollisionTraceFlag::UseDefault,
        1 => CollisionTraceFlag::UseSimpleAndComplex,
        2 => CollisionTraceFlag::UseSimpleAsComplex,
        3 => CollisionTraceFlag::UseComplexAsSimple,
        _ => return Err(invalid("invalid CollisionTraceFlag")),
    })
}
fn enabled_from_u8(v: u8) -> io::Result<CollisionEnabled> {
    Ok(match v {
        0 => CollisionEnabled::NoCollision,
        1 => CollisionEnabled::QueryOnly,
        2 => CollisionEnabled::PhysicsOnly,
        3 => CollisionEnabled::QueryAndPhysics,
        _ => return Err(invalid("invalid CollisionEnabled")),
    })
}

fn w_filter<W: Write>(w: &mut W, f: &CollisionFilter) -> io::Result<()> {
    w_u8(w, f.object_channel as u8)?;
    w_u8(w, f.enabled as u8)?;
    w_u32(w, f.block_mask)?;
    w_u32(w, f.overlap_mask)
}
fn r_filter<R: Read>(r: &mut Rd<R>) -> io::Result<CollisionFilter> {
    let object_channel = CollisionChannel::from_u8(r.u8()?).ok_or_else(|| invalid("invalid CollisionChannel"))?;
    let enabled = enabled_from_u8(r.u8()?)?;
    let block_mask = r.u32()?;
    let overlap_mask = r.u32()?;
    Ok(CollisionFilter {
        object_channel,
        enabled,
        block_mask,
        overlap_mask,
    })
}

fn w_sphere<W: Write>(w: &mut W, s: &SphereElem) -> io::Result<()> {
    w_vec3(w, s.center)?;
    w_f32(w, s.radius)
}
fn r_sphere<R: Read>(r: &mut Rd<R>) -> io::Result<SphereElem> {
    Ok(SphereElem {
        center: r.vec3()?,
        radius: r.f32()?,
    })
}
fn w_box<W: Write>(w: &mut W, b: &BoxElem) -> io::Result<()> {
    w_vec3(w, b.center)?;
    w_quat(w, b.rotation)?;
    w_vec3(w, b.half_extents)
}
fn r_box<R: Read>(r: &mut Rd<R>) -> io::Result<BoxElem> {
    Ok(BoxElem {
        center: r.vec3()?,
        rotation: r.quat()?,
        half_extents: r.vec3()?,
    })
}
fn w_capsule<W: Write>(w: &mut W, c: &CapsuleElem) -> io::Result<()> {
    w_vec3(w, c.center)?;
    w_quat(w, c.rotation)?;
    w_f32(w, c.radius)?;
    w_f32(w, c.half_height)
}
fn r_capsule<R: Read>(r: &mut Rd<R>) -> io::Result<CapsuleElem> {
    Ok(CapsuleElem {
        center: r.vec3()?,
        rotation: r.quat()?,
        radius: r.f32()?,
        half_height: r.f32()?,
    })
}

fn w_convex_mesh<W: Write>(w: &mut W, m: &PxConvexMesh) -> io::Result<()> {
    w_u32(w, m.version)?;
    w_count(w, m.vertices.len())?;
    for v in &m.vertices {
        w_vec3(w, *v)?;
    }
    w_count(w, m.polygons.len())?;
    for p in &m.polygons {
        w_vec3(w, p.normal)?;
        w_f32(w, p.d)?;
        w_u16(w, p.index_offset)?;
        w_u8(w, p.num_verts)?;
        w_u8(w, p.min_index)?;
    }
    w_count(w, m.indices.len())?;
    w.write_all(&m.indices)?;
    w_aabb(w, m.bounds)?;
    w_f32(w, m.mass)?;
    w_vec3(w, m.center_of_mass)?;
    w_f32(w, m.internal_radius)?;
    w_vec3(w, m.internal_extents)
}
fn r_convex_mesh<R: Read>(r: &mut Rd<R>) -> io::Result<PxConvexMesh> {
    let version = r.u32()?;
    let nv = r.count()?;
    let mut vertices = Vec::with_capacity(nv);
    for _ in 0..nv {
        vertices.push(r.vec3()?);
    }
    let np = r.count()?;
    let mut polygons = Vec::with_capacity(np);
    for _ in 0..np {
        polygons.push(HullPolygon {
            normal: r.vec3()?,
            d: r.f32()?,
            index_offset: r.u16()?,
            num_verts: r.u8()?,
            min_index: r.u8()?,
        });
    }
    let ni = r.count()?;
    let indices = r.bytes(ni)?;
    let bounds = r.aabb()?;
    let mass = r.f32()?;
    let center_of_mass = r.vec3()?;
    let internal_radius = r.f32()?;
    let internal_extents = r.vec3()?;
    Ok(PxConvexMesh {
        version,
        vertices,
        polygons,
        indices,
        bounds,
        mass,
        center_of_mass,
        internal_radius,
        internal_extents,
    })
}

fn w_convex<W: Write>(w: &mut W, c: &ConvexShape) -> io::Result<()> {
    w_convex_mesh(w, &c.mesh)?;
    w_transform(w, c.local_transform)?;
    w_aabb(w, c.local_bounds)
}
fn r_convex<R: Read>(r: &mut Rd<R>) -> io::Result<ConvexShape> {
    let mesh = r_convex_mesh(r)?;
    let local_transform = r.transform()?;
    let local_bounds = r.aabb()?;
    Ok(ConvexShape {
        mesh,
        local_transform,
        local_bounds,
    })
}

fn w_bvh<W: Write>(w: &mut W, bvh: &Bvh) -> io::Result<()> {
    w_count(w, bvh.nodes.len())?;
    for n in &bvh.nodes {
        for v in n.min {
            w_f32(w, v)?;
        }
        w_u32(w, n.left_or_first)?;
        for v in n.max {
            w_f32(w, v)?;
        }
        w_u32(w, n.count)?;
    }
    Ok(())
}
fn r_bvh<R: Read>(r: &mut Rd<R>) -> io::Result<Bvh> {
    let n = r.count()?;
    let mut nodes = Vec::with_capacity(n);
    for _ in 0..n {
        let mut min = [0.0f32; 3];
        for v in &mut min {
            *v = r.f32()?;
        }
        let left_or_first = r.u32()?;
        let mut max = [0.0f32; 3];
        for v in &mut max {
            *v = r.f32()?;
        }
        let count = r.u32()?;
        nodes.push(BvhNode {
            min,
            left_or_first,
            max,
            count,
        });
    }
    Ok(Bvh { nodes })
}

fn w_tri_mesh<W: Write>(w: &mut W, t: &AcceleratedTriMesh) -> io::Result<()> {
    w_count(w, t.vertices.len())?;
    for v in &t.vertices {
        w_vec3(w, *v)?;
    }
    w_count(w, t.triangles.len())?;
    for tri in &t.triangles {
        for idx in tri {
            w_u32(w, *idx)?;
        }
    }
    w_count(w, t.materials.len())?;
    for m in &t.materials {
        w_u16(w, *m)?;
    }
    w_count(w, t.orig_face_index.len())?;
    for f in &t.orig_face_index {
        w_u32(w, *f)?;
    }
    w_bvh(w, &t.bvh)?;
    w_aabb(w, t.bounds)?;
    w_u8(w, u8::from(t.double_sided))
}
fn r_tri_mesh<R: Read>(r: &mut Rd<R>) -> io::Result<AcceleratedTriMesh> {
    let nv = r.count()?;
    let mut vertices = Vec::with_capacity(nv);
    for _ in 0..nv {
        vertices.push(r.vec3()?);
    }
    let nt = r.count()?;
    let mut triangles = Vec::with_capacity(nt);
    for _ in 0..nt {
        triangles.push([r.u32()?, r.u32()?, r.u32()?]);
    }
    let nm = r.count()?;
    let mut materials = Vec::with_capacity(nm);
    for _ in 0..nm {
        materials.push(r.u16()?);
    }
    let no = r.count()?;
    let mut orig_face_index = Vec::with_capacity(no);
    for _ in 0..no {
        orig_face_index.push(r.u32()?);
    }
    let bvh = r_bvh(r)?;
    let bounds = r.aabb()?;
    let double_sided = r.bool()?;
    Ok(AcceleratedTriMesh {
        vertices,
        triangles,
        materials,
        orig_face_index,
        bvh,
        bounds,
        double_sided,
    })
}

fn w_heightfield<W: Write>(w: &mut W, h: &PxHeightField) -> io::Result<()> {
    w_u32(w, h.version)?;
    w_u32(w, h.rows)?;
    w_u32(w, h.columns)?;
    w_f32(w, h.thickness)?;
    w_f32(w, h.convex_edge_threshold)?;
    w_u16(w, h.flags)?;
    w_i16(w, h.min_height)?;
    w_i16(w, h.max_height)?;
    w_f32(w, h.collision_scale)?;
    w_count(w, h.samples.len())?;
    for s in &h.samples {
        w_i16(w, s.height)?;
        w_u8(w, s.material0_tess)?;
        w_u8(w, s.material1)?;
    }
    Ok(())
}
fn r_heightfield<R: Read>(r: &mut Rd<R>) -> io::Result<PxHeightField> {
    let version = r.u32()?;
    let rows = r.u32()?;
    let columns = r.u32()?;
    let thickness = r.f32()?;
    let convex_edge_threshold = r.f32()?;
    let flags = r.u16()?;
    let min_height = r.i16()?;
    let max_height = r.i16()?;
    let collision_scale = r.f32()?;
    let n = r.count()?;
    let mut samples = Vec::with_capacity(n);
    for _ in 0..n {
        samples.push(HeightFieldSample {
            height: r.i16()?,
            material0_tess: r.u8()?,
            material1: r.u8()?,
        });
    }
    Ok(PxHeightField {
        version,
        rows,
        columns,
        thickness,
        convex_edge_threshold,
        flags,
        min_height,
        max_height,
        collision_scale,
        samples,
    })
}

fn w_body_geometry<W: Write>(w: &mut W, b: &BodyGeometry) -> io::Result<()> {
    w_u8(w, trace_flag_to_u8(b.trace_flag))?;
    w_count(w, b.spheres.len())?;
    for s in &b.spheres {
        w_sphere(w, s)?;
    }
    w_count(w, b.boxes.len())?;
    for x in &b.boxes {
        w_box(w, x)?;
    }
    w_count(w, b.capsules.len())?;
    for c in &b.capsules {
        w_capsule(w, c)?;
    }
    w_count(w, b.convexes.len())?;
    for c in &b.convexes {
        w_convex(w, c)?;
    }
    match &b.tri_mesh {
        None => w_u8(w, 0)?,
        Some(tm) => {
            w_u8(w, 1)?;
            w_tri_mesh(w, tm)?;
        }
    }
    w_aabb(w, b.local_bounds)
}
fn r_body_geometry<R: Read>(r: &mut Rd<R>) -> io::Result<BodyGeometry> {
    let trace_flag = trace_flag_from_u8(r.u8()?)?;
    let ns = r.count()?;
    let mut spheres = Vec::with_capacity(ns);
    for _ in 0..ns {
        spheres.push(r_sphere(r)?);
    }
    let nb = r.count()?;
    let mut boxes = Vec::with_capacity(nb);
    for _ in 0..nb {
        boxes.push(r_box(r)?);
    }
    let nc = r.count()?;
    let mut capsules = Vec::with_capacity(nc);
    for _ in 0..nc {
        capsules.push(r_capsule(r)?);
    }
    let nx = r.count()?;
    let mut convexes = Vec::with_capacity(nx);
    for _ in 0..nx {
        convexes.push(r_convex(r)?);
    }
    let tri_mesh = match r.u8()? {
        0 => None,
        1 => Some(r_tri_mesh(r)?),
        _ => return Err(invalid("invalid tri_mesh tag")),
    };
    let local_bounds = r.aabb()?;
    Ok(BodyGeometry {
        trace_flag,
        spheres,
        boxes,
        capsules,
        convexes,
        tri_mesh,
        local_bounds,
    })
}

fn w_shape<W: Write>(w: &mut W, s: &ShapeGeometry) -> io::Result<()> {
    match s {
        ShapeGeometry::Sphere(x) => {
            w_u8(w, 0)?;
            w_sphere(w, x)
        }
        ShapeGeometry::Box(x) => {
            w_u8(w, 1)?;
            w_box(w, x)
        }
        ShapeGeometry::Capsule(x) => {
            w_u8(w, 2)?;
            w_capsule(w, x)
        }
        ShapeGeometry::Convex(x) => {
            w_u8(w, 3)?;
            w_convex(w, x)
        }
        ShapeGeometry::TriMesh(x) => {
            w_u8(w, 4)?;
            w_tri_mesh(w, x)
        }
        ShapeGeometry::HeightField(x) => {
            w_u8(w, 5)?;
            w_heightfield(w, x)
        }
        ShapeGeometry::Body(x) => {
            w_u8(w, 6)?;
            w_body_geometry(w, x)
        }
    }
}
fn r_shape<R: Read>(r: &mut Rd<R>) -> io::Result<ShapeGeometry> {
    Ok(match r.u8()? {
        0 => ShapeGeometry::Sphere(r_sphere(r)?),
        1 => ShapeGeometry::Box(r_box(r)?),
        2 => ShapeGeometry::Capsule(r_capsule(r)?),
        3 => ShapeGeometry::Convex(r_convex(r)?),
        4 => ShapeGeometry::TriMesh(r_tri_mesh(r)?),
        5 => ShapeGeometry::HeightField(r_heightfield(r)?),
        6 => ShapeGeometry::Body(r_body_geometry(r)?),
        _ => return Err(invalid("invalid shape tag")),
    })
}

impl GeometryStore {
    /// Writes the whole store deterministically (shape order = `ShapeId` order).
    pub fn write_to<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w_count(w, self.shapes().len())?;
        for s in self.shapes() {
            w_shape(w, s)?;
        }
        Ok(())
    }

    /// Reads a store written by [`GeometryStore::write_to`].
    pub fn read_from<R: Read>(r: R) -> io::Result<Self> {
        let mut rd = Rd { r };
        let n = rd.count()?;
        let mut shapes = Vec::with_capacity(n);
        for _ in 0..n {
            shapes.push(r_shape(&mut rd)?);
        }
        Ok(Self::from_shapes(shapes))
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.write_to(&mut v)?;
        Ok(v)
    }

    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        Self::read_from(bytes)
    }
}

impl StaticScene {
    /// Deterministically encodes this scene (geometry store, bodies, filters, BVH).
    pub fn write_to<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(STATIC_SCENE_CACHE_MAGIC)?;
        w_u32(w, STATIC_SCENE_CACHE_VERSION)?;
        self.geometry.write_to(w)?;
        w_count(w, self.bodies.len())?;
        for b in &self.bodies {
            for v in b.pos {
                w_f32(w, v)?;
            }
            for v in b.rot_xyz {
                w_f32(w, v)?;
            }
            for v in b.scale {
                w_f32(w, v)?;
            }
            w_u32(w, b.shape_id)?;
            w_u32(w, b.user_id)?;
            w_u16(w, b.filter_id)?;
            w_u16(w, b.flags)?;
        }
        w_count(w, self.filters.len())?;
        for f in &self.filters {
            w_filter(w, f)?;
        }
        w_bvh(w, &self.bvh)
    }

    /// Decodes a scene written by [`StaticScene::write_to`], validating magic/version and
    /// body shape/filter references so corrupt streams fail instead of panicking later.
    pub fn read_from<R: Read>(r: R) -> io::Result<Self> {
        let mut rd = Rd { r };
        let magic = rd.fixed::<8>()?;
        if magic.as_slice() != STATIC_SCENE_CACHE_MAGIC.as_slice() {
            return Err(invalid("invalid StaticScene cache magic"));
        }
        let version = rd.u32()?;
        if version != STATIC_SCENE_CACHE_VERSION {
            return Err(invalid("unsupported StaticScene cache version"));
        }
        let geometry = {
            let n = rd.count()?;
            let mut shapes = Vec::with_capacity(n);
            for _ in 0..n {
                shapes.push(r_shape(&mut rd)?);
            }
            GeometryStore::from_shapes(shapes)
        };
        let nb = rd.count()?;
        let mut bodies = Vec::with_capacity(nb);
        for _ in 0..nb {
            let mut pos = [0.0f32; 3];
            for v in &mut pos {
                *v = rd.f32()?;
            }
            let mut rot_xyz = [0.0f32; 3];
            for v in &mut rot_xyz {
                *v = rd.f32()?;
            }
            let mut scale = [0.0f32; 3];
            for v in &mut scale {
                *v = rd.f32()?;
            }
            bodies.push(StaticBody {
                pos,
                rot_xyz,
                scale,
                shape_id: rd.u32()?,
                user_id: rd.u32()?,
                filter_id: rd.u16()?,
                flags: rd.u16()?,
            });
        }
        let nf = rd.count()?;
        let mut filters = Vec::with_capacity(nf);
        for _ in 0..nf {
            filters.push(r_filter(&mut rd)?);
        }
        let bvh = r_bvh(&mut rd)?;
        for b in &bodies {
            if (b.shape_id as usize) >= geometry.len() {
                return Err(invalid("body shape_id out of range"));
            }
            if (b.filter_id as usize) >= filters.len() {
                return Err(invalid("body filter_id out of range"));
            }
        }
        Ok(Self {
            geometry,
            bodies,
            filters,
            bvh,
        })
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.write_to(&mut v)?;
        Ok(v)
    }

    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        Self::read_from(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{CollisionChannel, CollisionFilter, QueryFilter};
    use crate::geometry::ShapeId;
    use crate::math::Transform;
    use crate::scene::StaticSceneBuilder;

    fn sample_scene() -> StaticScene {
        let mut store = GeometryStore::new();
        let sphere = store.add_sphere(25.0);
        let bx = store.add_box(Vec3::new(10.0, 20.0, 30.0));
        let cap = store.add_capsule(15.0, 40.0);
        let convex = store.add_convex(ConvexShape::from_box(Vec3::splat(20.0)));
        let tm = AcceleratedTriMesh::new(
            vec![
                Vec3::new(-100.0, -100.0, 5.0),
                Vec3::new(100.0, -100.0, 5.0),
                Vec3::new(100.0, 100.0, 5.0),
                Vec3::new(-100.0, 100.0, 5.0),
            ],
            vec![[0, 1, 2], [0, 2, 3]],
            vec![3, 4],
            true,
        );
        let tri = store.add_trimesh(tm);
        let hf = PxHeightField::from_heights(3, 3, 100.0, vec![0, 128, 256, 0, 128, 256, 0, 128, 256]);
        let hf_id = store.add_heightfield(hf);
        let mut b = StaticSceneBuilder::new(store);
        let f = CollisionFilter::ground_terrain();
        assert!(b.add_body(sphere, Transform::from_translation(Vec3::new(0.0, 0.0, 100.0)), f, 11));
        assert!(b.add_body(bx, Transform::from_translation(Vec3::new(200.0, 0.0, 100.0)), f, 12));
        assert!(b.add_body(cap, Transform::from_translation(Vec3::new(400.0, 0.0, 100.0)), f, 13));
        assert!(b.add_body(convex, Transform::from_translation(Vec3::new(600.0, 0.0, 100.0)), f, 14));
        assert!(b.add_body(tri, Transform::IDENTITY, f, 15));
        assert!(b.add_body(hf_id, Transform::IDENTITY, f, 16));
        b.build()
    }

    #[test]
    fn static_scene_cache_round_trip_is_byte_identical() {
        let scene = sample_scene();
        let bytes = scene.to_bytes().unwrap();
        let back = StaticScene::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes().unwrap(), bytes, "re-encode must be deterministic");
        assert_eq!(back.body_count(), scene.body_count());
        assert_eq!(back.geometry.len(), scene.geometry.len());
        assert_eq!(back.bvh.nodes.len(), scene.bvh.nodes.len());
        let q = QueryFilter::by_channel(CollisionChannel::GroundTrace);
        for (s, e) in [
            (Vec3::new(0.0, 0.0, 500.0), Vec3::new(0.0, 0.0, -500.0)),
            (Vec3::new(600.0, 0.0, 500.0), Vec3::new(600.0, 0.0, -500.0)),
            (Vec3::new(50.0, 50.0, 500.0), Vec3::new(50.0, 50.0, -500.0)),
        ] {
            assert_eq!(
                scene.line_trace_single(s, e, &q),
                back.line_trace_single(s, e, &q),
                "raycast mismatch {s:?}->{e:?}"
            );
            assert_eq!(
                scene.sweep_capsule(s, e, 42.0, 48.0, Quat::IDENTITY, &q),
                back.sweep_capsule(s, e, 42.0, 48.0, Quat::IDENTITY, &q),
                "capsule sweep mismatch {s:?}->{e:?}"
            );
        }
        let ov = scene.overlap_capsule(Vec3::new(0.0, 0.0, 100.0), 42.0, 48.0, Quat::IDENTITY, &q);
        assert_eq!(
            ov,
            back.overlap_capsule(Vec3::new(0.0, 0.0, 100.0), 42.0, 48.0, Quat::IDENTITY, &q)
        );
        let _ = ShapeId(0);
    }

    #[test]
    fn static_scene_cache_rejects_truncated_and_bad_magic() {
        let scene = sample_scene();
        let bytes = scene.to_bytes().unwrap();
        assert!(StaticScene::from_bytes(&bytes[..bytes.len() / 2]).is_err());
        let mut bad = bytes.clone();
        bad[0] ^= 0xFF;
        assert!(StaticScene::from_bytes(&bad).is_err());
        let mut bad_ver = bytes.clone();
        bad_ver[8] = 99;
        assert!(StaticScene::from_bytes(&bad_ver).is_err());
    }
}
