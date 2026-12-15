//! Cooked UE 4.5 / ARK `ARecastNavMesh` binary reader, writer, tile index, and runtime
//! `NavMesh` link builder.
//!
//! Verified byte-for-byte against `ShooterGameServer.pdb` (`ARecastNavMesh::Serialize` at
//! `0x2794ad0`, `FPImplRecastNavMesh::Serialize` at `0x278df10`,
//! `FPImplRecastNavMesh::SerializeRecastMeshTile` at `0x278e5e0`) and real `Gen2.umap`
//! (`RecastNavMesh-Common_0`, 1.58 GB, 242,933 tiles, `NavMeshVersion = 10`).

use std::collections::HashMap;

use ark_package::{Package, props::Value};
use ue_archive::{Reader, Writer};

/// `'DNAV'` (`0x444E4156`) — Detour tile magic.
pub const DT_NAVMESH_MAGIC: i32 = 0x444E_4156;
/// Detour navmesh binary version used in UE 4.5 / ASE.
pub const DT_NAVMESH_VERSION: i32 = 7;
/// UE 4.5 / ASE `ARecastNavMesh` minimum compatible archive version.
pub const NAVMESHVER_MIN_COMPATIBLE: u32 = 10;
/// Maximum vertices per Detour polygon (`DT_VERTS_PER_POLYGON`).
pub const DT_VERTS_PER_POLYGON: usize = 6;
/// Flag set on `DtPoly::neis[i]` when the edge connects to an external (adjacent tile) link.
pub const DT_EXT_LINK: u16 = 0x8000;
/// Sentinel indicating the end of a polygon's `DtLink` chain.
pub const DT_NULL_LINK: u32 = 0xFFFF_FFFF;
/// `DtOffMeshConnection::flags` bit for bidirectional off-mesh links.
pub const DT_OFFMESH_CON_BIDIR: u8 = 1;
/// `DtPoly::poly_type()` values (top 2 bits of `area_and_type`).
pub const DT_POLYTYPE_GROUND: u8 = 0;
pub const DT_POLYTYPE_OFFMESH_POINT: u8 = 1;
pub const DT_POLYTYPE_OFFMESH_SEGMENT: u8 = 2;
/// Maximum walkable area ID (6 bits, 0..64).
pub const DT_MAX_AREAS: usize = 64;
/// Default UE4 walkable area ID (`RECAST_DEFAULT_AREA = 63`).
pub const RECAST_DEFAULT_AREA: u8 = 63;

/// Packed 64-bit polygon reference matching UE 4.5 Detour (`dtPolyRef`).
/// Encodes `(tile_index, poly_index)` with 1-based non-zero validity (`0` = invalid).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PolyRef(pub u64);

impl PolyRef {
    pub const INVALID: PolyRef = PolyRef(0);

    #[inline]
    pub const fn new(tile_index: u32, poly_index: u32) -> Self {
        // Bit 63 set so tile 0, poly 0 is never 0 (INVALID).
        Self((1u64 << 63) | ((tile_index as u64) << 24) | (poly_index as u64 & 0x00FF_FFFF))
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }

    #[inline]
    pub const fn tile_index(self) -> usize {
        ((self.0 >> 24) & 0x007F_FFFF_FFFF) as usize
    }

    #[inline]
    pub const fn poly_index(self) -> usize {
        (self.0 & 0x00FF_FFFF) as usize
    }
}

/// `dtNavMeshParams` (28 bytes on disk).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DtNavMeshParams {
    pub orig: [f32; 3],
    pub tile_width: f32,
    pub tile_height: f32,
    pub max_tiles: i32,
    pub max_polys: i32,
}

impl DtNavMeshParams {
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        Ok(Self {
            orig: [r.f32()?, r.f32()?, r.f32()?],
            tile_width: r.f32()?,
            tile_height: r.f32()?,
            max_tiles: r.i32()?,
            max_polys: r.i32()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        for v in self.orig {
            w.f32(v);
        }
        w.f32(self.tile_width);
        w.f32(self.tile_height);
        w.i32(self.max_tiles);
        w.i32(self.max_polys);
    }
}

/// `dtMeshHeader` (116 bytes on disk, UE 4.5 customized with cluster & off-mesh segment counts).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DtMeshHeader {
    pub magic: i32,
    pub version: i32,
    pub x: i32,
    pub y: i32,
    pub layer: i32,
    pub user_id: u32,
    pub poly_count: i32,
    pub vert_count: i32,
    pub max_link_count: i32,
    pub detail_mesh_count: i32,
    pub detail_vert_count: i32,
    pub detail_tri_count: i32,
    pub bv_node_count: i32,
    pub off_mesh_con_count: i32,
    pub off_mesh_seg_con_count: i32,
    pub off_mesh_base: i32,
    pub off_mesh_seg_poly_base: i32,
    pub off_mesh_seg_vert_base: i32,
    pub walkable_height: f32,
    pub walkable_radius: f32,
    pub walkable_climb: f32,
    pub bmin: [f32; 3],
    pub bmax: [f32; 3],
    pub bv_quant_factor: f32,
    pub cluster_count: i32,
}

impl DtMeshHeader {
    /// Reads `dtMeshHeader` in the exact field order serialized by UE 4.5
    /// `FPImplRecastNavMesh::SerializeRecastMeshTile` (`ShooterGameServer.pdb` 0x278ea6d..0x278f323).
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        let magic = r.i32()?;
        let version = r.i32()?;
        if magic != DT_NAVMESH_MAGIC {
            return Err(format!("invalid dtMeshHeader magic {magic:#x} (expected {DT_NAVMESH_MAGIC:#x})"));
        }
        if version != DT_NAVMESH_VERSION {
            return Err(format!("unsupported dtMeshHeader version {version} (expected {DT_NAVMESH_VERSION})"));
        }
        let x = r.i32()?;
        let y = r.i32()?;
        let layer = r.i32()?;
        let user_id = r.u32()?;
        let poly_count = r.i32()?;
        let vert_count = r.i32()?;
        let max_link_count = r.i32()?;
        let detail_mesh_count = r.i32()?;
        let detail_vert_count = r.i32()?;
        let detail_tri_count = r.i32()?;
        let bv_node_count = r.i32()?;
        let off_mesh_con_count = r.i32()?;
        let off_mesh_base = r.i32()?;
        let walkable_height = r.f32()?;
        let walkable_radius = r.f32()?;
        let walkable_climb = r.f32()?;
        let bmin = [r.f32()?, r.f32()?, r.f32()?];
        let bmax = [r.f32()?, r.f32()?, r.f32()?];
        let bv_quant_factor = r.f32()?;
        // UE 4.5 serializes clusterCount (+0x70) before offMeshSeg* (+0x38, +0x40, +0x44).
        let cluster_count = r.i32()?;
        let off_mesh_seg_con_count = r.i32()?;
        let off_mesh_seg_poly_base = r.i32()?;
        let off_mesh_seg_vert_base = r.i32()?;
        Ok(Self {
            magic,
            version,
            x,
            y,
            layer,
            user_id,
            poly_count,
            vert_count,
            max_link_count,
            detail_mesh_count,
            detail_vert_count,
            detail_tri_count,
            bv_node_count,
            off_mesh_con_count,
            off_mesh_seg_con_count,
            off_mesh_base,
            off_mesh_seg_poly_base,
            off_mesh_seg_vert_base,
            walkable_height,
            walkable_radius,
            walkable_climb,
            bmin,
            bmax,
            bv_quant_factor,
            cluster_count,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.i32(self.magic);
        w.i32(self.version);
        w.i32(self.x);
        w.i32(self.y);
        w.i32(self.layer);
        w.u32(self.user_id);
        w.i32(self.poly_count);
        w.i32(self.vert_count);
        w.i32(self.max_link_count);
        w.i32(self.detail_mesh_count);
        w.i32(self.detail_vert_count);
        w.i32(self.detail_tri_count);
        w.i32(self.bv_node_count);
        w.i32(self.off_mesh_con_count);
        w.i32(self.off_mesh_base);
        w.f32(self.walkable_height);
        w.f32(self.walkable_radius);
        w.f32(self.walkable_climb);
        for v in self.bmin {
            w.f32(v);
        }
        for v in self.bmax {
            w.f32(v);
        }
        w.f32(self.bv_quant_factor);
        w.i32(self.cluster_count);
        w.i32(self.off_mesh_seg_con_count);
        w.i32(self.off_mesh_seg_poly_base);
        w.i32(self.off_mesh_seg_vert_base);
    }
}

/// `dtPoly` (32 bytes on disk).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DtPoly {
    pub first_link: u32,
    pub verts: [u16; DT_VERTS_PER_POLYGON],
    pub neis: [u16; DT_VERTS_PER_POLYGON],
    pub flags: u16,
    pub vert_count: u8,
    pub area_and_type: u8,
}

impl DtPoly {
    #[inline]
    pub const fn area(&self) -> u8 {
        self.area_and_type & 0x3F
    }

    #[inline]
    pub const fn poly_type(&self) -> u8 {
        self.area_and_type >> 6
    }

    #[inline]
    pub const fn pack_area_and_type(area: u8, poly_type: u8) -> u8 {
        (area & 0x3F) | (poly_type << 6)
    }

    pub fn read(r: &mut Reader) -> Result<Self, String> {
        let first_link = r.u32()?;
        let mut verts = [0u16; DT_VERTS_PER_POLYGON];
        for v in &mut verts {
            *v = r.u16()?;
        }
        let mut neis = [0u16; DT_VERTS_PER_POLYGON];
        for n in &mut neis {
            *n = r.u16()?;
        }
        let flags = r.u16()?;
        let vert_count = r.u8()?;
        let area_and_type = r.u8()?;
        Ok(Self { first_link, verts, neis, flags, vert_count, area_and_type })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.first_link);
        for v in self.verts {
            w.u16(v);
        }
        for n in self.neis {
            w.u16(n);
        }
        w.u16(self.flags);
        w.u8(self.vert_count);
        w.u8(self.area_and_type);
    }
}

/// Runtime link between two polygons (same tile, adjacent tile border, or off-mesh connection).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtLink {
    pub target_ref: PolyRef,
    pub next: u32,
    pub edge: u8,
    pub side: u8,
    pub bmin: u8,
    pub bmax: u8,
}

/// `dtPolyDetail` (10 bytes on disk; runtime C++ struct is 12 bytes with tail padding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DtPolyDetail {
    pub vert_base: u32,
    pub tri_base: u32,
    pub vert_count: u8,
    pub tri_count: u8,
}

impl DtPolyDetail {
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        Ok(Self {
            vert_base: r.u32()?,
            tri_base: r.u32()?,
            vert_count: r.u8()?,
            tri_count: r.u8()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.vert_base);
        w.u32(self.tri_base);
        w.u8(self.vert_count);
        w.u8(self.tri_count);
    }
}

/// `dtBVNode` (16 bytes on disk): quantized AABB bounding-volume tree node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DtBVNode {
    pub bmin: [u16; 3],
    pub bmax: [u16; 3],
    /// Non-negative: polygon index; negative: escape offset (`-i` skips subtree).
    pub i: i32,
}

impl DtBVNode {
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        Ok(Self {
            bmin: [r.u16()?, r.u16()?, r.u16()?],
            bmax: [r.u16()?, r.u16()?, r.u16()?],
            i: r.i32()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        for v in self.bmin {
            w.u16(v);
        }
        for v in self.bmax {
            w.u16(v);
        }
        w.i32(self.i);
    }
}

/// `dtOffMeshConnection` (36 bytes on disk).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DtOffMeshConnection {
    /// Start endpoint `[0..3]` and end endpoint `[3..6]` in Recast coordinates.
    pub pos: [f32; 6],
    pub rad: f32,
    pub poly: u16,
    pub flags: u8,
    pub side: u8,
    pub user_id: u32,
}

impl DtOffMeshConnection {
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        let mut pos = [0.0_f32; 6];
        for p in &mut pos {
            *p = r.f32()?;
        }
        let rad = r.f32()?;
        let poly = r.u16()?;
        let flags = r.u8()?;
        let side = r.u8()?;
        let user_id = r.u32()?;
        Ok(Self { pos, rad, poly, flags, side, user_id })
    }

    pub fn write(&self, w: &mut Writer) {
        for p in self.pos {
            w.f32(p);
        }
        w.f32(self.rad);
        w.u16(self.poly);
        w.u8(self.flags);
        w.u8(self.side);
        w.u32(self.user_id);
    }
}

/// `dtOffMeshSegmentConnection` (60 bytes on disk, UE 4.5 extension).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DtOffMeshSegmentConnection {
    pub start_a: [f32; 3],
    pub end_a: [f32; 3],
    pub start_b: [f32; 3],
    pub end_b: [f32; 3],
    pub rad: f32,
    pub first_poly: u16,
    pub npolys: u8,
    pub flags: u8,
    pub user_id: u32,
}

impl DtOffMeshSegmentConnection {
    /// Serialized order in UE 4.5 (`startA`, `startB`, `endA`, `endB`, `rad`, `firstPoly`, `npolys`, `flags`, `userId`).
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        let start_a = [r.f32()?, r.f32()?, r.f32()?];
        let start_b = [r.f32()?, r.f32()?, r.f32()?];
        let end_a = [r.f32()?, r.f32()?, r.f32()?];
        let end_b = [r.f32()?, r.f32()?, r.f32()?];
        let rad = r.f32()?;
        let first_poly = r.u16()?;
        let npolys = r.u8()?;
        let flags = r.u8()?;
        let user_id = r.u32()?;
        Ok(Self { start_a, end_a, start_b, end_b, rad, first_poly, npolys, flags, user_id })
    }

    pub fn write(&self, w: &mut Writer) {
        for v in self.start_a {
            w.f32(v);
        }
        for v in self.start_b {
            w.f32(v);
        }
        for v in self.end_a {
            w.f32(v);
        }
        for v in self.end_b {
            w.f32(v);
        }
        w.f32(self.rad);
        w.u16(self.first_poly);
        w.u8(self.npolys);
        w.u8(self.flags);
        w.u32(self.user_id);
    }
}

/// `dtCluster` (12 bytes on disk: only `center[3]`; links are built at runtime).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DtCluster {
    pub center: [f32; 3],
}

/// One decoded Recast/Detour navmesh tile.
#[derive(Clone, Debug, PartialEq)]
pub struct NavTile {
    pub tile_ref_raw: u64,
    pub data_size_raw: i32,
    pub header: DtMeshHeader,
    pub verts: Vec<[f32; 3]>,
    pub polys: Vec<DtPoly>,
    pub detail_meshes: Vec<DtPolyDetail>,
    pub detail_verts: Vec<[f32; 3]>,
    pub detail_tris: Vec<[u8; 4]>,
    pub bv_nodes: Vec<DtBVNode>,
    pub off_mesh_cons: Vec<DtOffMeshConnection>,
    pub off_mesh_seg_cons: Vec<DtOffMeshSegmentConnection>,
    pub clusters: Vec<DtCluster>,
    pub poly_clusters: Vec<u16>,
    /// Runtime adjacency links (intra-tile, inter-tile border, and off-mesh links).
    pub links: Vec<DtLink>,
}

impl NavTile {
    /// Parses one tile from `FPImplRecastNavMesh::SerializeRecastMeshTile` bytes (starting at the
    /// 10 `i32` element counts).
    pub fn read_body(r: &mut Reader, tile_ref_raw: u64, data_size_raw: i32) -> Result<Self, String> {
        let vert_count = r.i32()?;
        let poly_count = r.i32()?;
        let max_link_count = r.i32()?;
        let detail_mesh_count = r.i32()?;
        let detail_vert_count = r.i32()?;
        let detail_tri_count = r.i32()?;
        let bv_node_count = r.i32()?;
        let off_mesh_con_count = r.i32()?;
        let off_mesh_seg_con_count = r.i32()?;
        let cluster_count = r.i32()?;

        let header = DtMeshHeader::read(r)?;
        if header.vert_count != vert_count
            || header.poly_count != poly_count
            || header.max_link_count != max_link_count
            || header.detail_mesh_count != detail_mesh_count
            || header.detail_vert_count != detail_vert_count
            || header.detail_tri_count != detail_tri_count
            || header.bv_node_count != bv_node_count
            || header.off_mesh_con_count != off_mesh_con_count
            || header.off_mesh_seg_con_count != off_mesh_seg_con_count
            || header.cluster_count != cluster_count
        {
            return Err("dtMeshHeader counts do not match tile stream counts".into());
        }

        let to_usize = |n: i32, what: &str| -> Result<usize, String> {
            usize::try_from(n).map_err(|_| format!("negative {what}: {n}"))
        };

        let vc = to_usize(vert_count, "vert_count")?;
        let pc = to_usize(poly_count, "poly_count")?;
        let dmc = to_usize(detail_mesh_count, "detail_mesh_count")?;
        let dvc = to_usize(detail_vert_count, "detail_vert_count")?;
        let dtc = to_usize(detail_tri_count, "detail_tri_count")?;
        let bvc = to_usize(bv_node_count, "bv_node_count")?;
        let omc = to_usize(off_mesh_con_count, "off_mesh_con_count")?;
        let omsc = to_usize(off_mesh_seg_con_count, "off_mesh_seg_con_count")?;
        let cc = to_usize(cluster_count, "cluster_count")?;
        let poly_cluster_count = if cc > 0 { to_usize(header.off_mesh_base, "off_mesh_base")? } else { 0 };

        let mut verts = Vec::with_capacity(vc);
        for _ in 0..vc {
            verts.push([r.f32()?, r.f32()?, r.f32()?]);
        }

        let mut polys = Vec::with_capacity(pc);
        for _ in 0..pc {
            polys.push(DtPoly::read(r)?);
        }

        let mut detail_meshes = Vec::with_capacity(dmc);
        for _ in 0..dmc {
            detail_meshes.push(DtPolyDetail::read(r)?);
        }

        let mut detail_verts = Vec::with_capacity(dvc);
        for _ in 0..dvc {
            detail_verts.push([r.f32()?, r.f32()?, r.f32()?]);
        }

        let mut detail_tris = Vec::with_capacity(dtc);
        for _ in 0..dtc {
            detail_tris.push([r.u8()?, r.u8()?, r.u8()?, r.u8()?]);
        }

        let mut bv_nodes = Vec::with_capacity(bvc);
        for _ in 0..bvc {
            bv_nodes.push(DtBVNode::read(r)?);
        }

        let mut off_mesh_cons = Vec::with_capacity(omc);
        for _ in 0..omc {
            off_mesh_cons.push(DtOffMeshConnection::read(r)?);
        }

        let mut off_mesh_seg_cons = Vec::with_capacity(omsc);
        for _ in 0..omsc {
            off_mesh_seg_cons.push(DtOffMeshSegmentConnection::read(r)?);
        }

        let mut clusters = Vec::with_capacity(cc);
        for _ in 0..cc {
            clusters.push(DtCluster { center: [r.f32()?, r.f32()?, r.f32()?] });
        }

        let mut poly_clusters = Vec::with_capacity(poly_cluster_count);
        for _ in 0..poly_cluster_count {
            poly_clusters.push(r.u16()?);
        }

        Ok(Self {
            tile_ref_raw,
            data_size_raw,
            header,
            verts,
            polys,
            detail_meshes,
            detail_verts,
            detail_tris,
            bv_nodes,
            off_mesh_cons,
            off_mesh_seg_cons,
            clusters,
            poly_clusters,
            links: Vec::new(),
        })
    }

    /// Writes this tile back in exact UE 4.5 `FPImplRecastNavMesh::SerializeRecastMeshTile` format.
    pub fn write_body(&self, w: &mut Writer) {
        w.i32(self.header.vert_count);
        w.i32(self.header.poly_count);
        w.i32(self.header.max_link_count);
        w.i32(self.header.detail_mesh_count);
        w.i32(self.header.detail_vert_count);
        w.i32(self.header.detail_tri_count);
        w.i32(self.header.bv_node_count);
        w.i32(self.header.off_mesh_con_count);
        w.i32(self.header.off_mesh_seg_con_count);
        w.i32(self.header.cluster_count);

        self.header.write(w);

        for v in &self.verts {
            w.f32(v[0]);
            w.f32(v[1]);
            w.f32(v[2]);
        }
        for p in &self.polys {
            p.write(w);
        }
        for dm in &self.detail_meshes {
            dm.write(w);
        }
        for dv in &self.detail_verts {
            w.f32(dv[0]);
            w.f32(dv[1]);
            w.f32(dv[2]);
        }
        for dt in &self.detail_tris {
            w.bytes(dt);
        }
        for bv in &self.bv_nodes {
            bv.write(w);
        }
        for omc in &self.off_mesh_cons {
            omc.write(w);
        }
        for omsc in &self.off_mesh_seg_cons {
            omsc.write(w);
        }
        for c in &self.clusters {
            w.f32(c.center[0]);
            w.f32(c.center[1]);
            w.f32(c.center[2]);
        }
        for &pc in &self.poly_clusters {
            w.u16(pc);
        }
    }

    /// Approximate heap memory usage of this decoded tile in bytes.
    pub fn approx_ram_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.verts.len() * std::mem::size_of::<[f32; 3]>()
            + self.polys.len() * std::mem::size_of::<DtPoly>()
            + self.detail_meshes.len() * std::mem::size_of::<DtPolyDetail>()
            + self.detail_verts.len() * std::mem::size_of::<[f32; 3]>()
            + self.detail_tris.len() * 4
            + self.bv_nodes.len() * std::mem::size_of::<DtBVNode>()
            + self.off_mesh_cons.len() * std::mem::size_of::<DtOffMeshConnection>()
            + self.off_mesh_seg_cons.len() * std::mem::size_of::<DtOffMeshSegmentConnection>()
            + self.clusters.len() * std::mem::size_of::<DtCluster>()
            + self.poly_clusters.len() * 2
            + self.links.len() * std::mem::size_of::<DtLink>()
    }
}

/// Lightweight entry in [`NavMeshTileIndex`] pointing directly into an immutable `.umap` or
/// `.navmesh` byte slice (zero duplication: only loads tiles whose bounds intersect queries).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileIndexEntry {
    pub tile_ref_raw: u64,
    pub data_size_raw: i32,
    pub body_offset: usize,
    pub body_len: usize,
    pub x: i32,
    pub y: i32,
    pub layer: i32,
    pub poly_count: i32,
    pub vert_count: i32,
    pub bmin: [f32; 3],
    pub bmax: [f32; 3],
}

/// Zero-duplication index over cooked Recast navmesh bytes (e.g. a memory-mapped 1.6 GB `.umap`).
/// Stores only 64 bytes per tile so a 243k-tile map indexes in ~15 MB and streams individual tiles
/// on demand without copying the entire file.
#[derive(Clone, Debug)]
pub struct NavMeshTileIndex {
    pub navmesh_version: u32,
    pub params: DtNavMeshParams,
    pub entries: Vec<TileIndexEntry>,
    pub grid: HashMap<(i32, i32), Vec<usize>>,
}

impl NavMeshTileIndex {
    /// Scans an `ARecastNavMesh` native byte buffer (starting at `NavMeshVersion`) without
    /// allocating vertex/polygon buffers.
    pub fn scan_recast_bytes(native: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(native);
        let navmesh_version = r.u32()?;
        let size_bytes = r.i32()?;
        if size_bytes == -1 {
            return Err("ARecastNavMesh references an external .navmesh sidecar file (size == -1)".into());
        }
        if navmesh_version < NAVMESHVER_MIN_COMPATIBLE {
            return Err(format!("NavMeshVersion {navmesh_version} < {NAVMESHVER_MIN_COMPATIBLE}"));
        }
        Self::scan_pimpl_stream(&mut r, navmesh_version)
    }

    /// Scans raw `FPImplRecastNavMesh::Serialize` bytes (either inline after the 8-byte header,
    /// or a standalone `.navmesh` sidecar file).
    pub fn scan_pimpl_stream(r: &mut Reader, navmesh_version: u32) -> Result<Self, String> {
        let num_tiles = r.i32()?;
        if num_tiles < 0 {
            return Err(format!("negative num_tiles {num_tiles}"));
        }
        let params = DtNavMeshParams::read(r)?;
        let mut entries = Vec::with_capacity(num_tiles as usize);
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();

        for _ in 0..num_tiles {
            let tile_ref_raw = r.u64()?;
            let data_size_raw = r.i32()?;
            if tile_ref_raw == u64::MAX || data_size_raw == 0 {
                continue;
            }
            let body_offset = r.pos();
            let vc = r.i32()?;
            let pc = r.i32()?;
            let _mlc = r.i32()?;
            let dmc = r.i32()?;
            let dvc = r.i32()?;
            let dtc = r.i32()?;
            let bvc = r.i32()?;
            let omc = r.i32()?;
            let omsc = r.i32()?;
            let cc = r.i32()?;
            let hdr = DtMeshHeader::read(r)?;
            let poly_cluster_count = if cc > 0 { hdr.off_mesh_base.max(0) as usize } else { 0 };

            let skip = (vc.max(0) as usize) * 12
                + (pc.max(0) as usize) * 32
                + (dmc.max(0) as usize) * 10
                + (dvc.max(0) as usize) * 12
                + (dtc.max(0) as usize) * 4
                + (bvc.max(0) as usize) * 16
                + (omc.max(0) as usize) * 36
                + (omsc.max(0) as usize) * 60
                + (cc.max(0) as usize) * 12
                + poly_cluster_count * 2;
            r.bytes(skip)?;
            let body_len = r.pos() - body_offset;
            let idx = entries.len();
            entries.push(TileIndexEntry {
                tile_ref_raw,
                data_size_raw,
                body_offset,
                body_len,
                x: hdr.x,
                y: hdr.y,
                layer: hdr.layer,
                poly_count: hdr.poly_count,
                vert_count: hdr.vert_count,
                bmin: hdr.bmin,
                bmax: hdr.bmax,
            });
            grid.entry((hdr.x, hdr.y)).or_default().push(idx);
        }

        Ok(Self { navmesh_version, params, entries, grid })
    }

    /// Decodes a single indexed tile on demand from the original `native` byte buffer.
    pub fn load_tile(&self, native: &[u8], index: usize) -> Result<NavTile, String> {
        let e = self.entries.get(index).ok_or_else(|| format!("tile index {index} out of bounds"))?;
        let slice = native
            .get(e.body_offset..e.body_offset + e.body_len)
            .ok_or("indexed tile slice outside buffer")?;
        let mut r = Reader::new(slice);
        NavTile::read_body(&mut r, e.tile_ref_raw, e.data_size_raw)
    }

    /// Materializes a [`NavMesh`] containing only the indexed tiles whose `(x, y)` grid coordinates
    /// fall inside `[min_x..=max_x, min_y..=max_y]`.
    pub fn load_region(&self, native: &[u8], min_x: i32, max_x: i32, min_y: i32, max_y: i32) -> Result<NavMesh, String> {
        let mut mesh = NavMesh::new(self.navmesh_version, self.params);
        for (i, e) in self.entries.iter().enumerate() {
            if e.x >= min_x && e.x <= max_x && e.y >= min_y && e.y <= max_y {
                let tile = self.load_tile(native, i)?;
                mesh.add_tile(tile);
            }
        }
        Ok(mesh)
    }
}

/// Extracted `ARecastNavMesh` properties from a cooked `.umap` export.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavMeshActorProps {
    pub export_name: String,
    pub agent_radius: f32,
    pub agent_max_height: f32,
    pub is_sidecar: bool,
}

/// Complete runtime Detour navigation mesh built from cooked UE 4.5 Recast tiles.
#[derive(Clone, Debug)]
pub struct NavMesh {
    pub navmesh_version: u32,
    pub params: DtNavMeshParams,
    pub props: NavMeshActorProps,
    pub tiles: Vec<NavTile>,
    /// Tile indices grouped by `(header.x, header.y)` for O(1) spatial neighbor lookup.
    pub tile_grid: HashMap<(i32, i32), Vec<usize>>,
}

impl NavMesh {
    pub fn new(navmesh_version: u32, params: DtNavMeshParams) -> Self {
        Self {
            navmesh_version,
            params,
            props: NavMeshActorProps::default(),
            tiles: Vec::new(),
            tile_grid: HashMap::new(),
        }
    }

    /// Extracts and parses the first `RecastNavMesh` export directly from a cooked `.umap`
    /// [`Package`] and its raw file bytes (zero duplication of non-navmesh exports).
    pub fn from_umap_package(pkg: &Package, file_bytes: &[u8]) -> Result<Self, String> {
        let exp = pkg
            .exports
            .iter()
            .find(|e| pkg.class_of(e).eq_ignore_ascii_case("RecastNavMesh"))
            .ok_or("no RecastNavMesh export found in .umap package")?;
        let data = pkg.export_data(file_bytes, exp)?;
        let body = pkg.read_body(data, exp.class, exp.object_flags)?;

        let mut actor_props = NavMeshActorProps {
            export_name: pkg.name(exp.object_name),
            agent_radius: 35.0,
            agent_max_height: 144.0,
            is_sidecar: false,
        };
        if let Some(props) = &body.props {
            for p in &props.props {
                let pname = pkg.name(p.name);
                match (pname.as_str(), &p.value) {
                    ("AgentRadius", Value::F32(bits)) => actor_props.agent_radius = f32::from_bits(*bits),
                    ("AgentMaxHeight", Value::F32(bits)) => actor_props.agent_max_height = f32::from_bits(*bits),
                    _ => {}
                }
            }
        }

        let mut mesh = Self::from_recast_bytes(body.native)?;
        mesh.props = actor_props;
        Ok(mesh)
    }

    /// Parses `ARecastNavMesh` native bytes (`NavMeshVersion`, `SizeBytes`, then `FPImplRecastNavMesh`).
    pub fn from_recast_bytes(native: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(native);
        let navmesh_version = r.u32()?;
        let size_bytes = r.i32()?;
        if size_bytes == -1 {
            return Err("ARecastNavMesh uses sidecar .navmesh file (size_bytes == -1)".into());
        }
        if navmesh_version < NAVMESHVER_MIN_COMPATIBLE {
            return Err(format!("NavMeshVersion {navmesh_version} < {NAVMESHVER_MIN_COMPATIBLE}"));
        }
        if size_bytes <= 4 {
            return Ok(Self::new(navmesh_version, DtNavMeshParams::default()));
        }
        Self::from_pimpl_stream(&mut r, navmesh_version)
    }

    /// Parses raw `FPImplRecastNavMesh::Serialize` stream (also matches standalone `.navmesh` sidecars).
    pub fn from_pimpl_stream(r: &mut Reader, navmesh_version: u32) -> Result<Self, String> {
        let num_tiles = r.i32()?;
        if num_tiles < 0 {
            return Err(format!("negative num_tiles {num_tiles}"));
        }
        let params = DtNavMeshParams::read(r)?;
        let mut mesh = Self::new(navmesh_version, params);
        mesh.tiles.reserve(num_tiles as usize);

        for _ in 0..num_tiles {
            let tile_ref_raw = r.u64()?;
            let data_size_raw = r.i32()?;
            if tile_ref_raw == u64::MAX || data_size_raw == 0 {
                continue;
            }
            let tile = NavTile::read_body(r, tile_ref_raw, data_size_raw)?;
            mesh.add_tile(tile);
        }
        Ok(mesh)
    }

    /// Serializes this `NavMesh` back into exact `ARecastNavMesh` native bytes.
    pub fn write_recast_bytes(&self) -> Vec<u8> {
        let mut payload = Writer::default();
        payload.i32(self.tiles.len() as i32);
        self.params.write(&mut payload);
        for tile in &self.tiles {
            payload.u64(tile.tile_ref_raw);
            payload.i32(tile.data_size_raw);
            tile.write_body(&mut payload);
        }
        let payload_bytes = payload.into_vec();

        let mut out = Writer::default();
        out.u32(self.navmesh_version);
        // UE 4.5 writes RecastNavMeshSizeBytes = 4 + payload_bytes.len().
        out.i32((4 + payload_bytes.len()) as i32);
        out.bytes(&payload_bytes);
        out.into_vec()
    }

    /// Inserts a decoded tile and builds its intra-tile, off-mesh, and inter-tile portal links
    /// (matching `dtNavMesh::addTile`).
    pub fn add_tile(&mut self, mut tile: NavTile) -> usize {
        let tile_idx = self.tiles.len();
        let tx = tile.header.x;
        let ty = tile.header.y;

        // Reset runtime link lists before building fresh links.
        tile.links.clear();
        for p in &mut tile.polys {
            p.first_link = DT_NULL_LINK;
        }

        // 1. Intra-tile polygon links + off-mesh connections within this tile.
        connect_int_links(&mut tile, tile_idx as u32);
        connect_int_off_mesh_links(&mut tile, tile_idx as u32);

        self.tiles.push(tile);
        self.tile_grid.entry((tx, ty)).or_default().push(tile_idx);

        // 2. Inter-tile border portal links with all 4 cardinal neighbor tile coordinates.
        // Side encoding matches Detour: 0 = +X, 2 = +Z, 4 = -X, 6 = -Z.
        const DIRS: [(i32, i32, u8, u8); 4] = [
            (1, 0, 0, 4),
            (0, 1, 2, 6),
            (-1, 0, 4, 0),
            (0, -1, 6, 2),
        ];
        for (dx, dy, side, opp_side) in DIRS {
            if let Some(nei_indices) = self.tile_grid.get(&(tx + dx, ty + dy)).cloned() {
                for nei_idx in nei_indices {
                    if nei_idx != tile_idx {
                        self.connect_ext_links_pair(tile_idx, nei_idx, side);
                        self.connect_ext_links_pair(nei_idx, tile_idx, opp_side);
                    }
                }
            }
        }

        tile_idx
    }

    /// Returns `(tile, poly)` for a valid [`PolyRef`].
    #[inline]
    pub fn get_tile_and_poly(&self, r: PolyRef) -> Option<(&NavTile, &DtPoly)> {
        if !r.is_valid() {
            return None;
        }
        let tile = self.tiles.get(r.tile_index())?;
        let poly = tile.polys.get(r.poly_index())?;
        Some((tile, poly))
    }

    /// Total polygon count across all loaded tiles.
    pub fn total_polys(&self) -> usize {
        self.tiles.iter().map(|t| t.polys.len()).sum()
    }

    /// Total vertex count across all loaded tiles.
    pub fn total_verts(&self) -> usize {
        self.tiles.iter().map(|t| t.verts.len()).sum()
    }

    /// Approximate total heap memory usage in bytes.
    pub fn approx_ram_bytes(&self) -> usize {
        self.tiles.iter().map(NavTile::approx_ram_bytes).sum::<usize>()
            + self.tile_grid.len() * 48
    }

    /// Computes tile grid coordinates `(tx, ty)` containing Recast point `pt`.
    pub fn calc_tile_loc(&self, pt: [f32; 3]) -> (i32, i32) {
        if self.params.tile_width <= 0.0 || self.params.tile_height <= 0.0 {
            return (0, 0);
        }
        let tx = ((pt[0] - self.params.orig[0]) / self.params.tile_width).floor() as i32;
        let ty = ((pt[2] - self.params.orig[2]) / self.params.tile_height).floor() as i32;
        (tx, ty)
    }

    /// Connects portal edges on `src_idx` facing `side` to overlapping polygons in `dst_idx`.
    fn connect_ext_links_pair(&mut self, src_idx: usize, dst_idx: usize, side: u8) {
        let mut new_links: Vec<(usize, DtLink)> = Vec::new();
        {
            let src = &self.tiles[src_idx];
            let dst = &self.tiles[dst_idx];
            let climb = src.header.walkable_climb.max(dst.header.walkable_climb).max(1.0);

            for (pi, poly) in src.polys.iter().enumerate() {
                if poly.poly_type() != DT_POLYTYPE_GROUND {
                    continue;
                }
                let nv = poly.vert_count as usize;
                for j in 0..nv {
                    let nei = poly.neis[j];
                    if (nei & DT_EXT_LINK) == 0 {
                        continue;
                    }
                    let dir = (nei & 0xFF) as u8;
                    if dir != side {
                        continue;
                    }
                    let va = src.verts[poly.verts[j] as usize];
                    let vb = src.verts[poly.verts[(j + 1) % nv] as usize];
                    let portals = find_connecting_polys(va, vb, dst, opp_side_of(side), climb);
                    for (dst_poly_idx, tmin, tmax) in portals {
                        let bmin = (tmin.clamp(0.0, 1.0) * 255.0).round() as u8;
                        let bmax = (tmax.clamp(0.0, 1.0) * 255.0).round() as u8;
                        new_links.push((
                            pi,
                            DtLink {
                                target_ref: PolyRef::new(dst_idx as u32, dst_poly_idx as u32),
                                next: DT_NULL_LINK,
                                edge: j as u8,
                                side,
                                bmin,
                                bmax,
                            },
                        ));
                    }
                }
            }
        }

        let src = &mut self.tiles[src_idx];
        for (pi, mut link) in new_links {
            let link_idx = src.links.len() as u32;
            link.next = src.polys[pi].first_link;
            src.polys[pi].first_link = link_idx;
            src.links.push(link);
        }
    }
}

#[inline]
fn opp_side_of(side: u8) -> u8 {
    (side + 4) & 7
}

fn push_link(tile: &mut NavTile, poly_idx: usize, mut link: DtLink) {
    let idx = tile.links.len() as u32;
    link.next = tile.polys[poly_idx].first_link;
    tile.polys[poly_idx].first_link = idx;
    tile.links.push(link);
}

/// Builds internal polygon-to-polygon links within one tile (matching `dtNavMesh::connectIntLinks`).
fn connect_int_links(tile: &mut NavTile, tile_idx: u32) {
    let n = tile.polys.len();
    for i in 0..n {
        if tile.polys[i].poly_type() != DT_POLYTYPE_GROUND {
            continue;
        }
        let nv = tile.polys[i].vert_count as usize;
        // Iterate backwards so the linked list preserves ascending edge order.
        for j in (0..nv).rev() {
            let nei = tile.polys[i].neis[j];
            if nei == 0 || (nei & DT_EXT_LINK) != 0 {
                continue;
            }
            let target_poly = (nei - 1) as u32;
            if (target_poly as usize) < n {
                push_link(
                    tile,
                    i,
                    DtLink {
                        target_ref: PolyRef::new(tile_idx, target_poly),
                        next: DT_NULL_LINK,
                        edge: j as u8,
                        side: 0xFF,
                        bmin: 0,
                        bmax: 255,
                    },
                );
            }
        }
    }
}

/// Connects off-mesh connection polygons to the ground polygons containing their start/end points.
fn connect_int_off_mesh_links(tile: &mut NavTile, tile_idx: u32) {
    let cons = tile.off_mesh_cons.clone();
    for con in cons {
        let poly_idx = con.poly as usize;
        if poly_idx >= tile.polys.len() {
            continue;
        }
        let start = [con.pos[0], con.pos[1], con.pos[2]];
        let end = [con.pos[3], con.pos[4], con.pos[5]];
        let start_ground = find_nearest_ground_poly_in_tile(tile, start, con.rad.max(50.0));
        let end_ground = find_nearest_ground_poly_in_tile(tile, end, con.rad.max(50.0));
        let (Some(sg), Some(eg)) = (start_ground, end_ground) else {
            continue;
        };

        // Start ground poly -> off-mesh poly -> end ground poly.
        push_link(
            tile,
            sg,
            DtLink {
                target_ref: PolyRef::new(tile_idx, poly_idx as u32),
                next: DT_NULL_LINK,
                edge: 0xFF,
                side: 0xFF,
                bmin: 0,
                bmax: 255,
            },
        );
        push_link(
            tile,
            poly_idx,
            DtLink {
                target_ref: PolyRef::new(tile_idx, eg as u32),
                next: DT_NULL_LINK,
                edge: 1,
                side: 0xFF,
                bmin: 0,
                bmax: 255,
            },
        );
        // Back link from off-mesh poly to start ground poly (always present for traversal/portals).
        push_link(
            tile,
            poly_idx,
            DtLink {
                target_ref: PolyRef::new(tile_idx, sg as u32),
                next: DT_NULL_LINK,
                edge: 0,
                side: 0xFF,
                bmin: 0,
                bmax: 255,
            },
        );
        if (con.flags & DT_OFFMESH_CON_BIDIR) != 0 {
            push_link(
                tile,
                eg,
                DtLink {
                    target_ref: PolyRef::new(tile_idx, poly_idx as u32),
                    next: DT_NULL_LINK,
                    edge: 0xFF,
                    side: 0xFF,
                    bmin: 0,
                    bmax: 255,
                },
            );
        }
    }
}

fn find_nearest_ground_poly_in_tile(tile: &NavTile, pt: [f32; 3], max_rad: f32) -> Option<usize> {
    let mut best = None;
    let mut best_d2 = max_rad * max_rad;
    for (pi, poly) in tile.polys.iter().enumerate() {
        if poly.poly_type() != DT_POLYTYPE_GROUND {
            continue;
        }
        let nv = poly.vert_count as usize;
        if nv < 3 {
            continue;
        }
        let mut cx = 0.0_f32;
        let mut cy = 0.0_f32;
        let mut cz = 0.0_f32;
        let mut verts = [[0.0_f32; 3]; DT_VERTS_PER_POLYGON];
        for (slot, &vi) in verts.iter_mut().zip(&poly.verts[..nv]) {
            let v = tile.verts[vi as usize];
            *slot = v;
            cx += v[0];
            cy += v[1];
            cz += v[2];
        }
        let mut edged = [0.0_f32; DT_VERTS_PER_POLYGON];
        let mut edget = [0.0_f32; DT_VERTS_PER_POLYGON];
        let inside = crate::math::dt_distance_pt_poly_edges_sq(pt, &verts[..nv], &mut edged[..nv], &mut edget[..nv]);
        let d2 = if inside {
            let dy = pt[1] - (cy / nv as f32);
            dy * dy * 0.25
        } else {
            let min_edge = edged[..nv].iter().copied().fold(f32::INFINITY, f32::min);
            let _ = (cx, cz);
            min_edge
        };
        if d2 <= best_d2 {
            best_d2 = d2;
            best = Some(pi);
        }
    }
    best
}

/// Projects portal edge `(va, vb)` onto the slab axis orthogonal to `side`, matching Detour `calcSlabEndPoints`.
fn calc_slab_endpoints(va: [f32; 3], vb: [f32; 3], side: u8) -> ([f32; 2], [f32; 2]) {
    if side == 0 || side == 4 {
        if va[2] < vb[2] {
            ([va[2], va[1]], [vb[2], vb[1]])
        } else {
            ([vb[2], vb[1]], [va[2], va[1]])
        }
    } else if va[0] < vb[0] {
        ([va[0], va[1]], [vb[0], vb[1]])
    } else {
        ([vb[0], vb[1]], [va[0], va[1]])
    }
}

fn get_slab_coord(va: [f32; 3], side: u8) -> f32 {
    if side == 0 || side == 4 { va[0] } else { va[2] }
}

/// Finds polygons in `target` tile whose border edge on `target_side` overlaps `(va, vb)`.
fn find_connecting_polys(
    va: [f32; 3],
    vb: [f32; 3],
    target: &NavTile,
    target_side: u8,
    climb: f32,
) -> Vec<(usize, f32, f32)> {
    let mut out = Vec::new();
    let (amin, amax) = calc_slab_endpoints(va, vb, target_side);
    let apos = get_slab_coord(va, target_side);
    let mut in_min = amin[0];
    let mut in_max = amax[0];
    if (in_max - in_min).abs() < 1e-4 {
        return out;
    }
    let m = DT_EXT_LINK | (target_side as u16);

    for (pi, poly) in target.polys.iter().enumerate() {
        if poly.poly_type() != DT_POLYTYPE_GROUND {
            continue;
        }
        let nv = poly.vert_count as usize;
        for j in 0..nv {
            if poly.neis[j] != m {
                continue;
            }
            let vc = target.verts[poly.verts[j] as usize];
            let vd = target.verts[poly.verts[(j + 1) % nv] as usize];
            let bpos = get_slab_coord(vc, target_side);
            if (apos - bpos).abs() > 0.05 {
                continue;
            }
            let (bmin, bmax) = calc_slab_endpoints(vc, vd, target_side);
            let overlap_min = in_min.max(bmin[0]);
            let overlap_max = in_max.min(bmax[0]);
            if overlap_max - overlap_min <= 1e-3 {
                continue;
            }
            // Check height overlap within walkable climb tolerance.
            let y_a_mid = 0.5 * (amin[1] + amax[1]);
            let y_b_mid = 0.5 * (bmin[1] + bmax[1]);
            if (y_a_mid - y_b_mid).abs() > climb + 5.0 {
                continue;
            }
            let denom = in_max - in_min;
            let tmin = ((overlap_min - in_min) / denom).clamp(0.0, 1.0);
            let tmax = ((overlap_max - in_min) / denom).clamp(0.0, 1.0);
            out.push((pi, tmin, tmax));
            let _ = (&mut in_min, &mut in_max);
            break;
        }
    }
    out
}

/// Builds a synthetic grid of cooked Recast tiles (in Recast coordinates, with BVTree, detail
/// meshes, internal/external links, and optional off-mesh jump links) for offline testing & benchmarking.
pub fn build_grid_navmesh(
    tiles_x: usize,
    tiles_y: usize,
    cells_per_tile: usize,
    cell_size: f32,
    blocked_cells: &[(usize, usize)],
    off_mesh_jumps: &[([f32; 3], [f32; 3], bool)],
) -> NavMesh {
    let tile_span = (cells_per_tile as f32) * cell_size;
    let params = DtNavMeshParams {
        orig: [0.0, 0.0, 0.0],
        tile_width: tile_span,
        tile_height: tile_span,
        max_tiles: (tiles_x * tiles_y).max(1) as i32,
        max_polys: 1 << 20,
    };
    let mut mesh = NavMesh::new(NAVMESHVER_MIN_COMPATIBLE, params);
    let is_blocked = |gx: usize, gy: usize| blocked_cells.contains(&(gx, gy));

    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let x0 = tx as f32 * tile_span;
            let z0 = ty as f32 * tile_span;
            let stride = cells_per_tile + 1;
            let mut verts = Vec::with_capacity(stride * stride);
            for cz in 0..=cells_per_tile {
                for cx in 0..=cells_per_tile {
                    verts.push([x0 + cx as f32 * cell_size, 0.0, z0 + cz as f32 * cell_size]);
                }
            }

            // Map cell (cx, cz) -> 1-based poly index (0 if blocked).
            let mut cell_poly = vec![0u16; cells_per_tile * cells_per_tile];
            let mut polys = Vec::new();
            for cz in 0..cells_per_tile {
                for cx in 0..cells_per_tile {
                    let gx = tx * cells_per_tile + cx;
                    let gy = ty * cells_per_tile + cz;
                    if is_blocked(gx, gy) {
                        continue;
                    }
                    let pi = polys.len();
                    cell_poly[cz * cells_per_tile + cx] = (pi + 1) as u16;
                    // Detour CCW order in XZ looking from +Y down (consistent with dt_tri_area_2d):
                    // v0=(x, z), v1=(x, z+1), v2=(x+1, z+1), v3=(x+1, z)
                    let v0 = (cz * stride + cx) as u16;
                    let v1 = ((cz + 1) * stride + cx) as u16;
                    let v2 = ((cz + 1) * stride + (cx + 1)) as u16;
                    let v3 = (cz * stride + (cx + 1)) as u16;
                    polys.push(DtPoly {
                        first_link: DT_NULL_LINK,
                        verts: [v0, v1, v2, v3, 0, 0],
                        neis: [0; DT_VERTS_PER_POLYGON],
                        flags: 1,
                        vert_count: 4,
                        area_and_type: DtPoly::pack_area_and_type(RECAST_DEFAULT_AREA, DT_POLYTYPE_GROUND),
                    });
                }
            }

            // Fill internal and border neighbor indices:
            // edge 0: v0->v1 (-X border, side 4)
            // edge 1: v1->v2 (+Z border, side 2)
            // edge 2: v2->v3 (+X border, side 0)
            // edge 3: v3->v0 (-Z border, side 6)
            for cz in 0..cells_per_tile {
                for cx in 0..cells_per_tile {
                    let p1 = cell_poly[cz * cells_per_tile + cx];
                    if p1 == 0 {
                        continue;
                    }
                    let poly = &mut polys[(p1 - 1) as usize];
                    // Edge 0: -X
                    poly.neis[0] = if cx > 0 {
                        cell_poly[cz * cells_per_tile + (cx - 1)]
                    } else if tx > 0 {
                        DT_EXT_LINK | 4
                    } else {
                        0
                    };
                    // Edge 1: +Z
                    poly.neis[1] = if cz + 1 < cells_per_tile {
                        cell_poly[(cz + 1) * cells_per_tile + cx]
                    } else if ty + 1 < tiles_y {
                        DT_EXT_LINK | 2
                    } else {
                        0
                    };
                    // Edge 2: +X
                    poly.neis[2] = if cx + 1 < cells_per_tile {
                        cell_poly[cz * cells_per_tile + (cx + 1)]
                    } else if tx + 1 < tiles_x {
                        DT_EXT_LINK
                    } else {
                        0
                    };
                    // Edge 3: -Z
                    poly.neis[3] = if cz > 0 {
                        cell_poly[(cz - 1) * cells_per_tile + cx]
                    } else if ty > 0 {
                        DT_EXT_LINK | 6
                    } else {
                        0
                    };
                }
            }

            let off_mesh_base = polys.len() as i32;
            let mut off_mesh_cons = Vec::new();
            for (ji, &(start, end, bidir)) in off_mesh_jumps.iter().enumerate() {
                if start[0] >= x0 && start[0] < x0 + tile_span && start[2] >= z0 && start[2] < z0 + tile_span {
                    let va = verts.len() as u16;
                    verts.push(start);
                    let vb = verts.len() as u16;
                    verts.push(end);
                    let om_poly_idx = polys.len() as u16;
                    polys.push(DtPoly {
                        first_link: DT_NULL_LINK,
                        verts: [va, vb, 0, 0, 0, 0],
                        neis: [0; DT_VERTS_PER_POLYGON],
                        flags: 1,
                        vert_count: 2,
                        area_and_type: DtPoly::pack_area_and_type(RECAST_DEFAULT_AREA, DT_POLYTYPE_OFFMESH_POINT),
                    });
                    off_mesh_cons.push(DtOffMeshConnection {
                        pos: [start[0], start[1], start[2], end[0], end[1], end[2]],
                        rad: cell_size * 0.5,
                        poly: om_poly_idx,
                        flags: if bidir { DT_OFFMESH_CON_BIDIR } else { 0 },
                        side: 0xFF,
                        user_id: (ji as u32) + 1,
                    });
                }
            }

            // Build detail meshes (2 triangles per quad ground poly).
            let mut detail_meshes = Vec::with_capacity(off_mesh_base as usize);
            let mut detail_tris = Vec::with_capacity((off_mesh_base as usize) * 2);
            for pi in 0..(off_mesh_base as usize) {
                let tri_base = detail_tris.len() as u32;
                detail_tris.push([0, 1, 2, 0]);
                detail_tris.push([0, 2, 3, 0]);
                detail_meshes.push(DtPolyDetail {
                    vert_base: 0,
                    tri_base,
                    vert_count: 0,
                    tri_count: 2,
                });
                let _ = pi;
            }

            let bmin = [x0, -10.0, z0];
            let bmax = [x0 + tile_span, 150.0, z0 + tile_span];
            let bv_quant_factor = if tile_span > 0.0 { 65535.0 / tile_span } else { 1.0 };
            let bv_nodes = build_bv_tree(&verts, &polys[..off_mesh_base as usize], bmin, bv_quant_factor);

            let header = DtMeshHeader {
                magic: DT_NAVMESH_MAGIC,
                version: DT_NAVMESH_VERSION,
                x: tx as i32,
                y: ty as i32,
                layer: 0,
                user_id: 0,
                poly_count: polys.len() as i32,
                vert_count: verts.len() as i32,
                max_link_count: (polys.len() * 6) as i32,
                detail_mesh_count: detail_meshes.len() as i32,
                detail_vert_count: 0,
                detail_tri_count: detail_tris.len() as i32,
                bv_node_count: bv_nodes.len() as i32,
                off_mesh_con_count: off_mesh_cons.len() as i32,
                off_mesh_seg_con_count: 0,
                off_mesh_base,
                off_mesh_seg_poly_base: polys.len() as i32,
                off_mesh_seg_vert_base: verts.len() as i32,
                walkable_height: 144.0,
                walkable_radius: 35.0,
                walkable_climb: 35.0,
                bmin,
                bmax,
                bv_quant_factor,
                cluster_count: 0,
            };

            let tile_ref_raw = ((ty as u64) << 16) | (tx as u64) | (1u64 << 48);
            let tile = NavTile {
                tile_ref_raw,
                data_size_raw: 1,
                header,
                verts,
                polys,
                detail_meshes,
                detail_verts: Vec::new(),
                detail_tris,
                bv_nodes,
                off_mesh_cons,
                off_mesh_seg_cons: Vec::new(),
                clusters: Vec::new(),
                poly_clusters: Vec::new(),
                links: Vec::new(),
            };
            mesh.add_tile(tile);
        }
    }
    mesh
}

/// Builds a Detour quantized BVTree over ground polygons (matching `createBVTree` in DetourNavMeshBuilder).
fn build_bv_tree(
    verts: &[[f32; 3]],
    polys: &[DtPoly],
    tile_bmin: [f32; 3],
    quant_factor: f32,
) -> Vec<DtBVNode> {
    #[derive(Clone, Copy)]
    struct Item {
        bmin: [u16; 3],
        bmax: [u16; 3],
        poly: i32,
    }
    if polys.is_empty() {
        return Vec::new();
    }
    let quant = |v: f32, o: f32| -> u16 {
        ((v - o) * quant_factor).clamp(0.0, 65535.0) as u16
    };
    let mut items: Vec<Item> = polys
        .iter()
        .enumerate()
        .map(|(pi, p)| {
            let nv = p.vert_count as usize;
            let mut mn = [f32::INFINITY; 3];
            let mut mx = [f32::NEG_INFINITY; 3];
            for k in 0..nv {
                let v = verts[p.verts[k] as usize];
                for a in 0..3 {
                    mn[a] = mn[a].min(v[a]);
                    mx[a] = mx[a].max(v[a]);
                }
            }
            Item {
                bmin: [quant(mn[0], tile_bmin[0]), quant(mn[1], tile_bmin[1]), quant(mn[2], tile_bmin[2])],
                bmax: [quant(mx[0], tile_bmin[0]), quant(mx[1], tile_bmin[1]), quant(mx[2], tile_bmin[2])],
                poly: pi as i32,
            }
        })
        .collect();

    let mut nodes = Vec::with_capacity(items.len() * 2);
    fn subdivide(items: &mut [Item], nodes: &mut Vec<DtBVNode>) {
        let cur = nodes.len();
        nodes.push(DtBVNode::default());
        if items.len() == 1 {
            nodes[cur] = DtBVNode { bmin: items[0].bmin, bmax: items[0].bmax, i: items[0].poly };
            return;
        }
        let mut mn = [u16::MAX; 3];
        let mut mx = [0u16; 3];
        for it in items.iter() {
            for a in 0..3 {
                mn[a] = mn[a].min(it.bmin[a]);
                mx[a] = mx[a].max(it.bmax[a]);
            }
        }
        let dx = mx[0].saturating_sub(mn[0]);
        let dy = mx[1].saturating_sub(mn[1]);
        let dz = mx[2].saturating_sub(mn[2]);
        let axis = if dx >= dy && dx >= dz { 0 } else if dy >= dz { 1 } else { 2 };
        items.sort_unstable_by_key(|it| it.bmin[axis]);
        let mid = items.len() / 2;
        subdivide(&mut items[..mid], nodes);
        subdivide(&mut items[mid..], nodes);
        let escape = (nodes.len() - cur) as i32;
        nodes[cur] = DtBVNode { bmin: mn, bmax: mx, i: -escape };
    }
    subdivide(&mut items, &mut nodes);
    nodes
}
