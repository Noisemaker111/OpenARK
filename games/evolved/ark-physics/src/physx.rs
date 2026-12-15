//! Binary parsers for cooked NVIDIA PhysX 3.3 / 3.4 collision payloads stored inside ARK UE 4.5
//! packages (`UBodySetup::CookedFormatData` `"PhysXPC"` and `ULandscapeHeightfieldCollisionComponent::CookedCollisionData`).
//!
//! Verified byte-for-byte against real ARK server packages (`ShooterGame/Content/PrimalEarth/**`
//! and `Maps/TheIslandSubMaps/LandscapeSublevel.umap`):
//! - `FPhysXFormatDataReader` container (`bLittleEndian`, `numConvex`, `numConvexNegX`, `bHasTriMesh`, `bHasTriMeshNegX`)
//! - `PxConvexMesh` (`NXS\x01CVXM` v13, `ICE\x01CLHL` v8, `ICE\x01CVHL` v8, optional `ICE\x01BGCV`/`ICE\x01VALE`)
//! - `PxTriangleMesh` (`NXS\x01MESH` v14, 8/16/32-bit indices, materials, face remap, big-endian `RTRE` RTree, extra trig data)
//! - `PxHeightField` (`NXS\x01HFHF` v1, 86-byte header, `rows * cols` 4-byte `PxHeightFieldSample`)

use crate::math::{Aabb, Vec3};

/// PhysX `PxHeightFieldMaterial::eHOLE` sentinel (7-bit material index 127 = no collision).
pub const HEIGHTFIELD_MATERIAL_HOLE: u8 = 127;

/// UE4 `LANDSCAPE_ZSCALE = 1.0 / 128.0` converting signed 16-bit heightfield samples to local Z.
pub const UE4_LANDSCAPE_ZSCALE: f32 = 1.0 / 128.0;

// PhysX 3.3 InternalMeshSerialFlag bits (verified on ARK cooked StaticMeshes).
const IMSF_MATERIALS: u32 = 1 << 0;
const IMSF_FACE_REMAP: u32 = 1 << 1;
const IMSF_8BIT_INDICES: u32 = 1 << 2;
const IMSF_16BIT_INDICES: u32 = 1 << 3;
const IMSF_ADJACENCIES: u32 = 1 << 4;

struct Cursor<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| format!("physx stream EOF: need {n} bytes at {} (len {})", self.pos, self.b.len()))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn skip(&mut self, n: usize) -> Result<(), String> {
        self.bytes(n)?;
        Ok(())
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }

    fn i16_le(&mut self) -> Result<i16, String> {
        Ok(i16::from_le_bytes(self.bytes(2)?.try_into().expect("2B")))
    }

    fn u16_le(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().expect("2B")))
    }

    fn i32_le(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.bytes(4)?.try_into().expect("4B")))
    }

    fn u32_le(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().expect("4B")))
    }

    fn u32_be(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().expect("4B")))
    }

    fn f32_le(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.bytes(4)?.try_into().expect("4B")))
    }

    fn vec3_le(&mut self) -> Result<Vec3, String> {
        Ok(Vec3::new(self.f32_le()?, self.f32_le()?, self.f32_le()?))
    }

    fn expect_tag(&mut self, tag: &[u8]) -> Result<(), String> {
        let at = self.pos;
        let got = self.bytes(tag.len())?;
        if got != tag {
            return Err(format!("expected tag {:?} at offset {at}, got {:?}", String::from_utf8_lossy(tag), got));
        }
        Ok(())
    }
}

/// Decoded contents of a UE4 `UBodySetup::CookedFormatData` `"PhysXPC"` bulk buffer.
#[derive(Clone, Debug, Default)]
pub struct PhysXFormatData {
    pub little_endian: bool,
    pub convex_meshes: Vec<Option<PxConvexMesh>>,
    pub convex_meshes_neg_x: Vec<Option<PxConvexMesh>>,
    pub tri_mesh: Option<PxTriangleMesh>,
    pub tri_mesh_neg_x: Option<PxTriangleMesh>,
}

impl PhysXFormatData {
    /// Parses a cooked `"PhysXPC"` buffer (matching `FPhysXFormatDataReader::FPhysXFormatDataReader`).
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut c = Cursor::new(bytes);
        let little_endian = c.u8()? != 0;
        if !little_endian {
            return Err("big-endian PhysXPC payloads are not supported".into());
        }
        let num_convex = c.i32_le()?;
        let num_convex_neg_x = c.i32_le()?;
        let has_tri = c.u8()? != 0;
        let has_tri_neg_x = c.u8()? != 0;
        if num_convex < 0 || num_convex_neg_x < 0 {
            return Err(format!("invalid convex counts: {num_convex}, {num_convex_neg_x}"));
        }

        let mut convex_meshes = Vec::with_capacity(num_convex as usize);
        for i in 0..num_convex {
            let valid = c.u8()? != 0;
            if valid {
                convex_meshes.push(Some(
                    PxConvexMesh::read_cursor(&mut c).map_err(|e| format!("convex[{i}]: {e}"))?,
                ));
            } else {
                convex_meshes.push(None);
            }
        }

        let mut convex_meshes_neg_x = Vec::with_capacity(num_convex_neg_x as usize);
        for i in 0..num_convex_neg_x {
            let valid = c.u8()? != 0;
            if valid {
                convex_meshes_neg_x.push(Some(
                    PxConvexMesh::read_cursor(&mut c).map_err(|e| format!("convex_neg_x[{i}]: {e}"))?,
                ));
            } else {
                convex_meshes_neg_x.push(None);
            }
        }

        let tri_mesh = if has_tri {
            Some(PxTriangleMesh::read_cursor(&mut c).map_err(|e| format!("tri_mesh: {e}"))?)
        } else {
            None
        };
        let tri_mesh_neg_x = if has_tri_neg_x {
            Some(PxTriangleMesh::read_cursor(&mut c).map_err(|e| format!("tri_mesh_neg_x: {e}"))?)
        } else {
            None
        };

        Ok(Self { little_endian, convex_meshes, convex_meshes_neg_x, tri_mesh, tri_mesh_neg_x })
    }
}

/// One planar polygon face of a `PxConvexMesh` (`HullPolygonData`, 20 bytes in PhysX 3.3/3.4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HullPolygon {
    /// Outward unit normal `(nx, ny, nz)`. Points inside satisfy `dot(normal, p) + d <= 0`.
    pub normal: Vec3,
    pub d: f32,
    pub index_offset: u16,
    pub num_verts: u8,
    pub min_index: u8,
}

/// Cooked PhysX 3.3/3.4 convex hull (`NXS\x01CVXM`).
#[derive(Clone, Debug)]
pub struct PxConvexMesh {
    pub version: u32,
    pub vertices: Vec<Vec3>,
    pub polygons: Vec<HullPolygon>,
    pub indices: Vec<u8>,
    pub bounds: Aabb,
    pub mass: f32,
    pub center_of_mass: Vec3,
    pub internal_radius: f32,
    pub internal_extents: Vec3,
}

impl PxConvexMesh {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut c = Cursor::new(bytes);
        Self::read_cursor(&mut c)
    }

    fn read_cursor(c: &mut Cursor<'_>) -> Result<Self, String> {
        c.expect_tag(b"NXS\x01CVXM")?;
        let version = c.u32_le()?;
        let _serial_flags = c.u32_le()?;
        c.expect_tag(b"ICE\x01CLHL")?;
        let _clhl_ver = c.u32_le()?;
        c.expect_tag(b"ICE\x01CVHL")?;
        let _cvhl_ver = c.u32_le()?;

        let nb_verts = c.u32_le()? as usize;
        let nb_edges = c.u32_le()? as usize;
        let nb_polygons = c.u32_le()? as usize;
        let nb_indices = c.u32_le()? as usize;

        let mut vertices = Vec::with_capacity(nb_verts);
        for _ in 0..nb_verts {
            vertices.push(c.vec3_le()?);
        }

        let mut polygons = Vec::with_capacity(nb_polygons);
        for _ in 0..nb_polygons {
            let nx = c.f32_le()?;
            let ny = c.f32_le()?;
            let nz = c.f32_le()?;
            let d = c.f32_le()?;
            let index_offset = c.u16_le()?;
            let num_verts = c.u8()?;
            let min_index = c.u8()?;
            polygons.push(HullPolygon {
                normal: Vec3::new(nx, ny, nz),
                d,
                index_offset,
                num_verts,
                min_index,
            });
        }

        let indices = c.bytes(nb_indices)?.to_vec();
        // facesByEdges8 (2 * nb_edges) + facesByVertices8 (3 * nb_verts) + mEdges (flag u32, 0 in cooked)
        c.skip(nb_edges * 2)?;
        c.skip(nb_verts * 3)?;
        let _extra_flags = c.u32_le()?;

        let bmin = c.vec3_le()?;
        let bmax = c.vec3_le()?;
        let bounds = Aabb::new(bmin, bmax);
        let mass = c.f32_le()?;
        c.skip(36)?; // 3x3 inertia tensor
        let center_of_mass = c.vec3_le()?;
        let gauss_map_limit = c.f32_le()?;

        // When gauss_map_limit != -1.0 (large convex hulls, e.g. rocks with >32 verts), PhysX 3.3
        // embeds BigConvexData (ICE\x01SUPM -> ICE\x01GAUS -> ICE\x01VALE) right before mInternal.
        if gauss_map_limit >= 0.0 {
            c.expect_tag(b"ICE\x01SUPM")?;
            let _supm_ver = c.u32_le()?;
            c.expect_tag(b"ICE\x01GAUS")?;
            let _gaus_ver = c.u32_le()?;
            let _subdiv = c.u32_le()?;
            let nb_samples = c.u32_le()? as usize;
            // Front + back hemispheres of the Gauss map: 2 * nb_samples bytes.
            c.skip(nb_samples * 2)?;
            c.expect_tag(b"ICE\x01VALE")?;
            let _vale_ver = c.u32_le()?;
            let val_verts = c.u32_le()? as usize;
            let val_adj = c.u32_le()? as usize;
            let max_val = c.u32_le()?;
            skip_compressed_indices(c, max_val, val_verts)?;
            c.skip(val_adj)?;
        }

        let internal_radius = c.f32_le()?;
        let internal_extents = c.vec3_le()?;

        Ok(Self {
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

    /// Approximate heap footprint in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.vertices.len() * size_of::<Vec3>()
            + self.polygons.len() * size_of::<HullPolygon>()
            + self.indices.len()
    }
}

/// Cooked PhysX 3.3/3.4 triangle mesh (`NXS\x01MESH`).
#[derive(Clone, Debug)]
pub struct PxTriangleMesh {
    pub version: u32,
    pub mesh_flags: u32,
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    pub materials: Vec<u16>,
    pub face_remap: Vec<u32>,
    pub geom_epsilon: f32,
    pub bounds: Aabb,
}

impl PxTriangleMesh {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut c = Cursor::new(bytes);
        Self::read_cursor(&mut c)
    }

    fn read_cursor(c: &mut Cursor<'_>) -> Result<Self, String> {
        c.expect_tag(b"NXS\x01MESH")?;
        let version = c.u32_le()?;
        let _serial_flags = c.u32_le()?;
        let mesh_flags = c.u32_le()?;
        let nb_verts = c.u32_le()? as usize;
        let nb_tris = c.u32_le()? as usize;

        let mut vertices = Vec::with_capacity(nb_verts);
        for _ in 0..nb_verts {
            vertices.push(c.vec3_le()?);
        }

        let mut triangles = Vec::with_capacity(nb_tris);
        if mesh_flags & IMSF_8BIT_INDICES != 0 {
            for _ in 0..nb_tris {
                triangles.push([c.u8()? as u32, c.u8()? as u32, c.u8()? as u32]);
            }
        } else if mesh_flags & IMSF_16BIT_INDICES != 0 {
            for _ in 0..nb_tris {
                triangles.push([c.u16_le()? as u32, c.u16_le()? as u32, c.u16_le()? as u32]);
            }
        } else {
            for _ in 0..nb_tris {
                triangles.push([c.u32_le()?, c.u32_le()?, c.u32_le()?]);
            }
        }

        let materials = if mesh_flags & IMSF_MATERIALS != 0 {
            let mut m = Vec::with_capacity(nb_tris);
            for _ in 0..nb_tris {
                m.push(c.u16_le()?);
            }
            m
        } else {
            Vec::new()
        };

        let face_remap = if mesh_flags & IMSF_FACE_REMAP != 0 {
            let max_id = c.u32_le()?;
            read_compressed_indices(c, max_id, nb_tris)?
        } else {
            Vec::new()
        };

        if mesh_flags & IMSF_ADJACENCIES != 0 {
            c.skip(nb_tris * 12)?;
        }

        // PhysX 3.3 RTree midphase header is BIG-ENDIAN ("RTRE" + 92B + total_pages * 112B).
        c.expect_tag(b"RTRE")?;
        let _rtree_ver = c.u32_be()?;
        c.skip(64)?; // mBoundsMin, mBoundsMax, mInvDiagonal, mDiagonalScaler (4 x Vec4)
        let _page_size = c.u32_be()?;
        let _num_root_pages = c.u32_be()?;
        let _num_levels = c.u32_be()?;
        let _total_nodes = c.u32_be()?;
        let total_pages = c.u32_be()? as usize;
        let _rtree_flags = c.u32_be()?;
        c.skip(total_pages * 112)?;

        let geom_epsilon = c.f32_le()?;
        let bmin = c.vec3_le()?;
        let bmax = c.vec3_le()?;
        let bounds = Aabb::new(bmin, bmax);

        let nb_extra_trig_data = c.u32_le()? as usize;
        c.skip(nb_extra_trig_data)?;

        Ok(Self { version, mesh_flags, vertices, triangles, materials, face_remap, geom_epsilon, bounds })
    }

    /// Approximate heap footprint in bytes (geometry only).
    pub fn memory_bytes(&self) -> usize {
        self.vertices.len() * size_of::<Vec3>()
            + self.triangles.len() * size_of::<[u32; 3]>()
            + self.materials.len() * size_of::<u16>()
    }
}

fn read_compressed_indices(c: &mut Cursor<'_>, max_val: u32, count: usize) -> Result<Vec<u32>, String> {
    let mut out = Vec::with_capacity(count);
    if max_val <= 0xff {
        for _ in 0..count {
            out.push(c.u8()? as u32);
        }
    } else if max_val <= 0xffff {
        for _ in 0..count {
            out.push(c.u16_le()? as u32);
        }
    } else {
        for _ in 0..count {
            out.push(c.u32_le()?);
        }
    }
    Ok(out)
}

fn skip_compressed_indices(c: &mut Cursor<'_>, max_val: u32, count: usize) -> Result<(), String> {
    if max_val <= 0xff {
        c.skip(count)
    } else if max_val <= 0xffff {
        c.skip(count * 2)
    } else {
        c.skip(count * 4)
    }
}

/// One 4-byte sample of a `PxHeightField` (`PxHeightFieldSample`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct HeightFieldSample {
    pub height: i16,
    /// Low 7 bits: triangle 0 material (`127` = hole). Bit 7: `tessFlag` (1 => diagonal (r,c)-(r+1,c+1)).
    pub material0_tess: u8,
    /// Low 7 bits: triangle 1 material (`127` = hole).
    pub material1: u8,
}

const _: () = assert!(size_of::<HeightFieldSample>() == 4);

impl HeightFieldSample {
    #[inline]
    pub const fn material0(self) -> u8 {
        self.material0_tess & 0x7f
    }

    #[inline]
    pub const fn material1(self) -> u8 {
        self.material1 & 0x7f
    }

    /// True when the quad diagonal connects `(r, c)` to `(r+1, c+1)`; false when `(r, c+1)` to `(r+1, c)`.
    #[inline]
    pub const fn tess_vertex0(self) -> bool {
        (self.material0_tess & 0x80) != 0
    }
}

/// One collidable heightfield cell triangle: `(v0, v1, v2, material_idx, face_index)`.
pub type HeightFieldTriangle = (Vec3, Vec3, Vec3, u16, u32);

/// Cooked PhysX 3.3/3.4 heightfield (`NXS\x01HFHF`) from `ULandscapeHeightfieldCollisionComponent`.
///
/// Coordinate mapping verified directly on TheIsland's 729 adjacent landscape tiles
/// (`LandscapeSublevel.umap`) and `ULandscapeHeightfieldCollisionComponent::CreatePhysicsState`:
/// - `row in 0..rows` maps to local `X = (rows - 1 - row) * collision_scale`
/// - `col in 0..columns` maps to local `Y = col * collision_scale`
/// - `sample.height` maps to local `Z = sample.height as f32 * (1.0 / 128.0)`
#[derive(Clone, Debug)]
pub struct PxHeightField {
    pub version: u32,
    pub rows: u32,
    pub columns: u32,
    pub thickness: f32,
    pub convex_edge_threshold: f32,
    pub flags: u16,
    pub min_height: i16,
    pub max_height: i16,
    pub collision_scale: f32,
    pub samples: Vec<HeightFieldSample>,
}

impl PxHeightField {
    /// Parses a cooked `NXS\x01HFHF` buffer.
    pub fn read(bytes: &[u8], collision_scale: f32) -> Result<Self, String> {
        let mut c = Cursor::new(bytes);
        c.expect_tag(b"NXS\x01HFHF")?;
        let version = c.u32_le()?;
        let rows = c.u32_le()?;
        let columns = c.u32_le()?;
        let _row_limit = c.f32_le()?;
        let _col_limit = c.f32_le()?;
        let _nb_cols_f = c.f32_le()?;
        let thickness = c.f32_le()?;
        let convex_edge_threshold = c.f32_le()?;
        let flags = c.u16_le()?;
        let format = c.u32_le()?;
        if format != 1 {
            return Err(format!("unsupported PxHeightFieldFormat {format} (expected 1 = eS16_TM)"));
        }
        let _bmin = c.vec3_le()?;
        let _bmax = c.vec3_le()?;
        let sample_stride = c.u32_le()?;
        let nb_samples = c.u32_le()?;
        let min_h_f = c.f32_le()?;
        let max_h_f = c.f32_le()?;

        let expected = rows
            .checked_mul(columns)
            .ok_or_else(|| format!("heightfield size overflow {rows}x{columns}"))?;
        if sample_stride != 4 || nb_samples != expected {
            return Err(format!(
                "heightfield header mismatch: stride={sample_stride}, nb_samples={nb_samples}, expected {expected}"
            ));
        }

        let mut samples = Vec::with_capacity(nb_samples as usize);
        for _ in 0..nb_samples {
            let height = c.i16_le()?;
            let material0_tess = c.u8()?;
            let material1 = c.u8()?;
            samples.push(HeightFieldSample { height, material0_tess, material1 });
        }
        if c.remaining() != 0 {
            return Err(format!("trailing {} bytes after HFHF samples", c.remaining()));
        }

        Ok(Self {
            version,
            rows,
            columns,
            thickness,
            convex_edge_threshold,
            flags,
            min_height: min_h_f.clamp(i16::MIN as f32, i16::MAX as f32) as i16,
            max_height: max_h_f.clamp(i16::MIN as f32, i16::MAX as f32) as i16,
            collision_scale: if collision_scale > 0.0 { collision_scale } else { 1.0 },
            samples,
        })
    }

    /// Creates a synthetic heightfield (for tests and procedural terrain).
    pub fn from_heights(rows: u32, columns: u32, collision_scale: f32, heights: Vec<i16>) -> Self {
        assert_eq!(heights.len(), (rows * columns) as usize);
        let min_height = heights.iter().copied().min().unwrap_or(0);
        let max_height = heights.iter().copied().max().unwrap_or(0);
        let samples = heights
            .into_iter()
            .map(|height| HeightFieldSample { height, material0_tess: 0, material1: 0 })
            .collect();
        Self {
            version: 1,
            rows,
            columns,
            thickness: -16.0,
            convex_edge_threshold: 0.0,
            flags: 1,
            min_height,
            max_height,
            collision_scale,
            samples,
        }
    }

    #[inline]
    pub fn sample(&self, r: u32, c: u32) -> HeightFieldSample {
        self.samples[(r * self.columns + c) as usize]
    }

    /// Local-space vertex `(x, y, z)` for grid sample `(r, c)` in UE4 coordinates.
    #[inline]
    pub fn local_vertex(&self, r: u32, c: u32) -> Vec3 {
        let s = self.sample(r, c);
        let x = (self.rows - 1 - r) as f32 * self.collision_scale;
        let y = c as f32 * self.collision_scale;
        let z = s.height as f32 * UE4_LANDSCAPE_ZSCALE;
        Vec3::new(x, y, z)
    }

    /// Local-space bounding box of this heightfield in UE4 coordinates (matches `CachedLocalBox`).
    pub fn local_bounds(&self) -> Aabb {
        if self.rows < 2 || self.columns < 2 {
            return Aabb::EMPTY;
        }
        Aabb::new(
            Vec3::new(0.0, 0.0, self.min_height as f32 * UE4_LANDSCAPE_ZSCALE),
            Vec3::new(
                (self.rows - 1) as f32 * self.collision_scale,
                (self.columns - 1) as f32 * self.collision_scale,
                self.max_height as f32 * UE4_LANDSCAPE_ZSCALE,
            ),
        )
    }

    /// Returns the up to 2 collidable triangles of cell `(qx, qy)` in local UE4 grid space,
    /// where `qx in 0..(rows - 1)` runs along `+X` (`r = rows - 2 - qx`) and `qy in 0..(columns - 1)` runs along `+Y`.
    /// Each entry is `(v0, v1, v2, material_idx, face_index)` with upward-facing winding (`+Z`).
    #[inline]
    pub fn cell_triangles(&self, qx: u32, qy: u32) -> [Option<HeightFieldTriangle>; 2] {
        // qx=0 covers local x in [0, scale], which corresponds to PhysX rows [rows-1, rows-2] (r = rows-2, r+1 = rows-1).
        let r = self.rows - 2 - qx;
        let c = qy;
        let s00 = self.sample(r, c); // (+X, 0)
        let v00 = self.local_vertex(r, c);
        let v10 = self.local_vertex(r + 1, c); // (0, 0)
        let v01 = self.local_vertex(r, c + 1); // (+X, +Y)
        let v11 = self.local_vertex(r + 1, c + 1); // (0, +Y)

        let cell_idx = (r * (self.columns - 1) + c) * 2;
        let m0 = s00.material0();
        let m1 = s00.material1();

        let (t0, t1) = if s00.tess_vertex0() {
            // Diagonal (r, c) <-> (r+1, c+1)
            ((v10, v00, v11), (v00, v01, v11))
        } else {
            // Diagonal (r, c+1) <-> (r+1, c)
            ((v10, v00, v01), (v10, v01, v11))
        };

        let out0 = (m0 != HEIGHTFIELD_MATERIAL_HOLE).then_some((t0.0, t0.1, t0.2, m0 as u16, cell_idx));
        let out1 = (m1 != HEIGHTFIELD_MATERIAL_HOLE).then_some((t1.0, t1.1, t1.2, m1 as u16, cell_idx + 1));
        [out0, out1]
    }

    /// Approximate heap footprint in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.samples.len() * size_of::<HeightFieldSample>()
    }
}
