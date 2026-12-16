//! Cooked UE 4.5 + ARK Recast navmesh binary reader, writer, and runtime tile graph (`dtNavMesh`).
//!
//! Binary layout verified against `ShooterGameServer.pdb` (`ARecastNavMesh::Serialize` `0x02794ad0`,
//! `FPImplRecastNavMesh::Serialize` `0x0278df10`, `FPImplRecastNavMesh::SerializeRecastMeshTile`
//! `0x0278e5e0`) and confirmed byte-for-byte on live `Gen2.umap` (`RecastNavMesh-Common`, 242,933
//! tiles, 1.58 GB).
//!
//! Key UE 4.5 / ARK details:
//! - `ARecastNavMesh` native stream begins with `nav_mesh_version: u32` (10 in ASE) and
//!   `recast_size_bytes: u32` (includes the 4-byte size field itself; `0xFFFFFFFF` means external
//!   `.navmesh` file; `<= 4` means empty).
//! - `FPImplRecastNavMesh` serializes `num_tiles: i32`, `dtNavMeshParams` (28 B), then for each
//!   tile: `tile_ref: u64`, `tile_data_size: i32`, followed (when `tile_ref != u64::MAX &&
//!   tile_data_size > 0`) by `SerializeRecastMeshTile`:
//!   1. 10 `i32` pre-counts: `vertCount`, `polyCount`, `maxLinkCount`, `detailMeshCount`,
//!      `detailVertCount`, `detailTriCount`, `bvNodeCount`, `offMeshConCount`,
//!      `offMeshSegConCount`, `clusterCount`.
//!   2. 29-field `dtMeshHeader` (116 B), with `offMeshSegConCount`, `offMeshSegPolyBase`,
//!      `offMeshSegVertBase` written at the end of the header.
//!   3. `verts`, `polys`, `detailMeshes` (10 B each on disk — no 2 B struct pad), `detailVerts`,
//!      `detailTris`, `bvTree`, `offMeshCons` (poly, flags, side, userId order), `offMeshSegs`
//!      (startA, startB, endA, endB, rad, firstPoly, npolys, flags, userId order), `clusters`
//!      (center only, 12 B each), `polyClusters` (`detailMeshCount` × `u16`).
//! - Runtime links (`dtLink`) are not stored on disk; [`NavMesh::from_recast_data`] reconstructs
//!   internal, cross-tile external, and off-mesh connection links identically to `dtNavMesh::addTile`.

use crate::math::{dist_pt_seg_sq_xz, dist_sq_3d};
use ark_package::props::{Props, Value};
use ark_package::Package;
use std::collections::HashMap;
use ue_archive::{Reader, Writer};

/// Detour tile header magic `'DNAV'` (`0x444E4156` in little-endian).
pub const DT_NAVMESH_MAGIC: i32 = 0x444E_4156;
/// Detour tile format version used by UE 4.5 / ASE.
pub const DT_NAVMESH_VERSION: i32 = 7;
/// Minimum `ARecastNavMesh::NavMeshVersion` in ASE (`0x0A`).
pub const NAVMESH_VERSION_ARK: u32 = 10;
/// Maximum vertices per Detour polygon (`DT_VERTS_PER_POLYGON`).
pub const DT_VERTS_PER_POLYGON: usize = 6;
/// External link flag on `dtPoly::neis[i]`.
pub const DT_EXT_LINK: u16 = 0x8000;
/// Sentinel indicating end of a polygon's link linked-list (`DT_NULL_LINK`).
pub const DT_NULL_LINK: u32 = 0xFFFF_FFFF;
/// Polygon type for regular ground navigation polygons (`DT_POLYTYPE_GROUND`).
pub const DT_POLYTYPE_GROUND: u8 = 0;
/// Polygon type for point-to-point off-mesh connections (`DT_POLYTYPE_OFFMESH_POINT`).
pub const DT_POLYTYPE_OFFMESH_POINT: u8 = 1;
/// Polygon type for segment off-mesh connections (`DT_POLYTYPE_OFFMESH_SEGMENT`).
pub const DT_POLYTYPE_OFFMESH_SEGMENT: u8 = 2;
/// Off-mesh connection bidirectional traversal flag (`DT_OFFMESH_CON_BIDIR`).
pub const DT_OFFMESH_CON_BIDIR: u8 = 1;
/// Sentinel `tile_ref` for empty tile entries.
pub const DT_INVALID_TILE_REF: u64 = u64::MAX;

/// 64-bit Detour polygon reference (salt | tile_index | poly_index).
pub type PolyRef = u64;
/// 64-bit Detour tile reference.
pub type TileRef = u64;

/// `dtNavMeshParams` (28 bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavMeshParams {
    pub orig: [f32; 3],
    pub tile_width: f32,
    pub tile_height: f32,
    pub max_tiles: i32,
    pub max_polys: i32,
}

impl Default for NavMeshParams {
    fn default() -> Self {
        Self { orig: [0.0; 3], tile_width: 5966.0, tile_height: 5966.0, max_tiles: 1024, max_polys: 1024 }
    }
}

/// `dtMeshHeader` (116 bytes, 29 fields).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshHeader {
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
    pub off_mesh_base: i32,
    pub walkable_height: f32,
    pub walkable_radius: f32,
    pub walkable_climb: f32,
    pub bmin: [f32; 3],
    pub bmax: [f32; 3],
    pub bv_quant_factor: f32,
    pub cluster_count: i32,
    pub off_mesh_seg_con_count: i32,
    pub off_mesh_seg_poly_base: i32,
    pub off_mesh_seg_vert_base: i32,
}

/// `dtPoly` (32 bytes on disk and in memory).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NavPoly {
    pub first_link: u32,
    pub verts: [u16; DT_VERTS_PER_POLYGON],
    pub neis: [u16; DT_VERTS_PER_POLYGON],
    pub flags: u16,
    pub vert_count: u8,
    pub area_and_type: u8,
}

impl NavPoly {
    #[inline]
    pub fn area(&self) -> u8 {
        self.area_and_type & 0x3F
    }

    #[inline]
    pub fn poly_type(&self) -> u8 {
        self.area_and_type >> 6
    }

    #[inline]
    pub fn set_area_and_type(&mut self, area: u8, poly_type: u8) {
        self.area_and_type = (area & 0x3F) | ((poly_type & 0x03) << 6);
    }

    #[inline]
    pub fn is_offmesh(&self) -> bool {
        self.poly_type() != DT_POLYTYPE_GROUND
    }
}

/// Runtime polygon adjacency link (`dtLink`, reconstructed on tile load).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NavLink {
    pub target: PolyRef,
    pub next: u32,
    pub edge: u8,
    pub side: u8,
    pub bmin: u8,
    pub bmax: u8,
}

/// `dtPolyDetail` (10 bytes on disk; 12 bytes padded in C++).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PolyDetail {
    pub vert_base: u32,
    pub tri_base: u32,
    pub vert_count: u8,
    pub tri_count: u8,
}

/// Quantized bounding volume hierarchy node (`dtBVNode`, 16 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BvNode {
    pub bmin: [u16; 3],
    pub bmax: [u16; 3],
    /// Non-negative: leaf polygon index. Negative: `-i` is the skip count to the next sibling subtree.
    pub i: i32,
}

/// Point-to-point off-mesh link (`dtOffMeshConnection`, 36 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OffMeshConnection {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub rad: f32,
    pub user_id: u32,
    pub poly: u16,
    pub flags: u8,
    pub side: u8,
}

impl OffMeshConnection {
    #[inline]
    pub fn is_bidirectional(&self) -> bool {
        self.flags & DT_OFFMESH_CON_BIDIR != 0
    }
}

/// Segment-to-segment off-mesh link (`dtOffMeshSegmentConnection`, 60 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OffMeshSegmentConnection {
    pub start_a: [f32; 3],
    pub end_a: [f32; 3],
    pub start_b: [f32; 3],
    pub end_b: [f32; 3],
    pub rad: f32,
    pub user_id: u32,
    pub first_poly: u16,
    pub npolys: u8,
    pub flags: u8,
}

/// Hierarchical cluster center (`dtCluster` serialized portion, 12 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NavCluster {
    pub center: [f32; 3],
}

/// Parsed cooked tile data (directly mirrors `SerializeRecastMeshTile`).
#[derive(Clone, Debug, PartialEq)]
pub struct CookedTile {
    pub tile_ref: TileRef,
    pub data_size: i32,
    pub header: MeshHeader,
    pub verts: Vec<[f32; 3]>,
    pub polys: Vec<NavPoly>,
    pub detail_meshes: Vec<PolyDetail>,
    pub detail_verts: Vec<[f32; 3]>,
    pub detail_tris: Vec<[u8; 4]>,
    pub bv_tree: Vec<BvNode>,
    pub off_mesh_cons: Vec<OffMeshConnection>,
    pub off_mesh_segs: Vec<OffMeshSegmentConnection>,
    pub clusters: Vec<NavCluster>,
    pub poly_clusters: Vec<u16>,
}

/// Tagged properties extracted from an `ARecastNavMesh` export in a `.umap` package.
#[derive(Clone, Debug, PartialEq)]
pub struct RecastNavMeshProps {
    pub export_name: String,
    pub tile_size_uu: f32,
    pub cell_size: f32,
    pub cell_height: f32,
    pub agent_radius: f32,
    pub agent_height: f32,
    pub agent_max_slope: f32,
    pub agent_max_step_height: f32,
    pub heuristic_scale: f32,
}

impl Default for RecastNavMeshProps {
    fn default() -> Self {
        Self {
            export_name: "RecastNavMesh-Default".into(),
            tile_size_uu: 5966.0,
            cell_size: 19.0,
            cell_height: 10.0,
            agent_radius: 34.0,
            agent_height: 144.0,
            agent_max_slope: 44.0,
            agent_max_step_height: 35.0,
            heuristic_scale: 0.999,
        }
    }
}

/// Full parsed `ARecastNavMesh` native payload.
#[derive(Clone, Debug, PartialEq)]
pub struct RecastNavMeshData {
    pub props: RecastNavMeshProps,
    pub nav_mesh_version: u32,
    pub external_file: bool,
    pub params: NavMeshParams,
    pub tiles: Vec<CookedTile>,
}

impl RecastNavMeshData {
    /// Reads all `ARecastNavMesh` exports from a cooked `.umap` package using `ark-package`.
    pub fn read_all_from_package(bytes: &[u8]) -> Result<Vec<Self>, String> {
        let pkg = Package::read(bytes)?;
        let mut out = Vec::new();
        for exp in &pkg.exports {
            let class = pkg.class_of(exp);
            if !class.eq_ignore_ascii_case("RecastNavMesh") {
                continue;
            }
            let data = pkg.export_data(bytes, exp)?;
            let body = pkg.read_body(data, exp.class, exp.object_flags)?;
            let mut props = RecastNavMeshProps { export_name: pkg.name(exp.object_name), ..Default::default() };
            if let Some(p) = &body.props {
                apply_recast_props(&pkg, p, &mut props);
            }
            let mut parsed = Self::read_native(body.native)?;
            parsed.props = props;
            out.push(parsed);
        }
        Ok(out)
    }

    /// Reads the first `ARecastNavMesh` export from a cooked `.umap` package.
    pub fn read_from_package(bytes: &[u8]) -> Result<Self, String> {
        Self::read_all_from_package(bytes)?
            .into_iter()
            .next()
            .ok_or_else(|| "package contains no RecastNavMesh export".to_string())
    }

    /// Parses the native `ARecastNavMesh::Serialize` stream (bytes after `UObject::Serialize`).
    pub fn read_native(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(bytes);
        let nav_mesh_version = r.u32().map_err(|e| format!("NavMeshVersion: {e}"))?;
        let recast_size_bytes = r.u32().map_err(|e| format!("RecastNavMeshSizeBytes: {e}"))?;
        if recast_size_bytes == u32::MAX {
            return Ok(Self {
                props: RecastNavMeshProps::default(),
                nav_mesh_version,
                external_file: true,
                params: NavMeshParams::default(),
                tiles: Vec::new(),
            });
        }
        if nav_mesh_version < NAVMESH_VERSION_ARK || recast_size_bytes <= 4 {
            return Ok(Self {
                props: RecastNavMeshProps::default(),
                nav_mesh_version,
                external_file: false,
                params: NavMeshParams::default(),
                tiles: Vec::new(),
            });
        }
        let payload_len = (recast_size_bytes - 4) as usize;
        let payload = r.bytes(payload_len).map_err(|e| format!("RecastNavMesh payload ({payload_len} B): {e}"))?;
        let (params, tiles) = read_pimpl_recast(payload)?;
        Ok(Self { props: RecastNavMeshProps::default(), nav_mesh_version, external_file: false, params, tiles })
    }

    /// Parses a raw `FPImplRecastNavMesh::Serialize` stream (such as an external `.navmesh` file).
    pub fn read_pimpl_stream(bytes: &[u8]) -> Result<Self, String> {
        let (params, tiles) = read_pimpl_recast(bytes)?;
        Ok(Self {
            props: RecastNavMeshProps::default(),
            nav_mesh_version: NAVMESH_VERSION_ARK,
            external_file: false,
            params,
            tiles,
        })
    }

    /// Writes the exact `ARecastNavMesh::Serialize` native payload (round-trips byte for byte).
    pub fn write_native(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u32(self.nav_mesh_version);
        if self.external_file {
            w.u32(u32::MAX);
            return w.into_vec();
        }
        if self.nav_mesh_version < NAVMESH_VERSION_ARK {
            w.u32(4);
            return w.into_vec();
        }
        let mut inner = Writer::default();
        write_pimpl_recast(&mut inner, self.params, &self.tiles);
        w.u32(u32::try_from(inner.len() + 4).expect("navmesh size fits in u32"));
        w.bytes(inner.as_slice());
        w.into_vec()
    }
}

fn apply_recast_props(pkg: &Package, props: &Props, out: &mut RecastNavMeshProps) {
    for p in &props.props {
        let name = pkg.name(p.name);
        let Value::F32(bits) = p.value else { continue };
        let v = f32::from_bits(bits);
        if name.eq_ignore_ascii_case("TileSizeUU") {
            out.tile_size_uu = v;
        } else if name.eq_ignore_ascii_case("CellSize") {
            out.cell_size = v;
        } else if name.eq_ignore_ascii_case("CellHeight") {
            out.cell_height = v;
        } else if name.eq_ignore_ascii_case("AgentRadius") {
            out.agent_radius = v;
        } else if name.eq_ignore_ascii_case("AgentHeight") {
            out.agent_height = v;
        } else if name.eq_ignore_ascii_case("AgentMaxSlope") {
            out.agent_max_slope = v;
        } else if name.eq_ignore_ascii_case("AgentMaxStepHeight") {
            out.agent_max_step_height = v;
        } else if name.eq_ignore_ascii_case("HeuristicScale") {
            out.heuristic_scale = v;
        }
    }
}

fn read_pimpl_recast(bytes: &[u8]) -> Result<(NavMeshParams, Vec<CookedTile>), String> {
    let mut r = Reader::new(bytes);
    let num_tiles = r.i32().map_err(|e| format!("num_tiles: {e}"))?;
    if num_tiles < 0 {
        return Err(format!("negative num_tiles: {num_tiles}"));
    }
    let params = NavMeshParams {
        orig: [r.f32()?, r.f32()?, r.f32()?],
        tile_width: r.f32()?,
        tile_height: r.f32()?,
        max_tiles: r.i32()?,
        max_polys: r.i32()?,
    };
    let mut tiles = Vec::with_capacity((num_tiles as usize).min(4096));
    for idx in 0..num_tiles {
        let tile_ref = r.u64().map_err(|e| format!("tile[{idx}] ref: {e}"))?;
        let data_size = r.i32().map_err(|e| format!("tile[{idx}] size: {e}"))?;
        if tile_ref == DT_INVALID_TILE_REF || data_size <= 0 {
            continue;
        }
        let tile = read_cooked_tile(&mut r, tile_ref, data_size).map_err(|e| format!("tile[{idx}]: {e}"))?;
        tiles.push(tile);
    }
    Ok((params, tiles))
}

fn write_pimpl_recast(w: &mut Writer, params: NavMeshParams, tiles: &[CookedTile]) {
    w.i32(i32::try_from(tiles.len()).expect("tile count fits in i32"));
    for c in params.orig {
        w.f32(c);
    }
    w.f32(params.tile_width);
    w.f32(params.tile_height);
    w.i32(params.max_tiles);
    w.i32(params.max_polys);
    for tile in tiles {
        w.u64(tile.tile_ref);
        w.i32(tile.data_size);
        if tile.tile_ref != DT_INVALID_TILE_REF && tile.data_size > 0 {
            write_cooked_tile(w, tile);
        }
    }
}

fn check_non_neg(n: i32, name: &str) -> Result<usize, String> {
    usize::try_from(n).map_err(|_| format!("negative {name}: {n}"))
}

fn read_cooked_tile(r: &mut Reader, tile_ref: TileRef, data_size: i32) -> Result<CookedTile, String> {
    // 10 pre-counts in exact `SerializeRecastMeshTile` order.
    let pre_vert = check_non_neg(r.i32()?, "pre.vertCount")?;
    let pre_poly = check_non_neg(r.i32()?, "pre.polyCount")?;
    let _pre_max_link = check_non_neg(r.i32()?, "pre.maxLinkCount")?;
    let pre_dmesh = check_non_neg(r.i32()?, "pre.detailMeshCount")?;
    let pre_dvert = check_non_neg(r.i32()?, "pre.detailVertCount")?;
    let pre_dtri = check_non_neg(r.i32()?, "pre.detailTriCount")?;
    let pre_bv = check_non_neg(r.i32()?, "pre.bvNodeCount")?;
    let pre_offmesh = check_non_neg(r.i32()?, "pre.offMeshConCount")?;
    let pre_offmesh_seg = check_non_neg(r.i32()?, "pre.offMeshSegConCount")?;
    let pre_cluster = check_non_neg(r.i32()?, "pre.clusterCount")?;

    // 29-field `dtMeshHeader` in exact `SerializeRecastMeshTile` order.
    let header = MeshHeader {
        magic: r.i32()?,
        version: r.i32()?,
        x: r.i32()?,
        y: r.i32()?,
        layer: r.i32()?,
        user_id: r.u32()?,
        poly_count: r.i32()?,
        vert_count: r.i32()?,
        max_link_count: r.i32()?,
        detail_mesh_count: r.i32()?,
        detail_vert_count: r.i32()?,
        detail_tri_count: r.i32()?,
        bv_node_count: r.i32()?,
        off_mesh_con_count: r.i32()?,
        off_mesh_base: r.i32()?,
        walkable_height: r.f32()?,
        walkable_radius: r.f32()?,
        walkable_climb: r.f32()?,
        bmin: [r.f32()?, r.f32()?, r.f32()?],
        bmax: [r.f32()?, r.f32()?, r.f32()?],
        bv_quant_factor: r.f32()?,
        cluster_count: r.i32()?,
        off_mesh_seg_con_count: r.i32()?,
        off_mesh_seg_poly_base: r.i32()?,
        off_mesh_seg_vert_base: r.i32()?,
    };
    if header.magic != DT_NAVMESH_MAGIC {
        return Err(format!("bad dtMeshHeader magic {:#x} (expected {:#x})", header.magic, DT_NAVMESH_MAGIC));
    }

    let mut verts = Vec::with_capacity(pre_vert);
    for _ in 0..pre_vert {
        verts.push([r.f32()?, r.f32()?, r.f32()?]);
    }

    let mut polys = Vec::with_capacity(pre_poly);
    for _ in 0..pre_poly {
        let first_link = r.u32()?;
        let mut pverts = [0u16; DT_VERTS_PER_POLYGON];
        for v in &mut pverts {
            *v = r.u16()?;
        }
        let mut neis = [0u16; DT_VERTS_PER_POLYGON];
        for n in &mut neis {
            *n = r.u16()?;
        }
        let flags = r.u16()?;
        let vert_count = r.u8()?;
        let area_and_type = r.u8()?;
        polys.push(NavPoly { first_link, verts: pverts, neis, flags, vert_count, area_and_type });
    }

    let mut detail_meshes = Vec::with_capacity(pre_dmesh);
    for _ in 0..pre_dmesh {
        detail_meshes.push(PolyDetail {
            vert_base: r.u32()?,
            tri_base: r.u32()?,
            vert_count: r.u8()?,
            tri_count: r.u8()?,
        });
    }

    let mut detail_verts = Vec::with_capacity(pre_dvert);
    for _ in 0..pre_dvert {
        detail_verts.push([r.f32()?, r.f32()?, r.f32()?]);
    }

    let mut detail_tris = Vec::with_capacity(pre_dtri);
    for _ in 0..pre_dtri {
        detail_tris.push([r.u8()?, r.u8()?, r.u8()?, r.u8()?]);
    }

    let mut bv_tree = Vec::with_capacity(pre_bv);
    for _ in 0..pre_bv {
        bv_tree.push(BvNode {
            bmin: [r.u16()?, r.u16()?, r.u16()?],
            bmax: [r.u16()?, r.u16()?, r.u16()?],
            i: r.i32()?,
        });
    }

    let mut off_mesh_cons = Vec::with_capacity(pre_offmesh);
    for _ in 0..pre_offmesh {
        let start = [r.f32()?, r.f32()?, r.f32()?];
        let end = [r.f32()?, r.f32()?, r.f32()?];
        let rad = r.f32()?;
        let poly = r.u16()?;
        let flags = r.u8()?;
        let side = r.u8()?;
        let user_id = r.u32()?;
        off_mesh_cons.push(OffMeshConnection { start, end, rad, user_id, poly, flags, side });
    }

    let mut off_mesh_segs = Vec::with_capacity(pre_offmesh_seg);
    for _ in 0..pre_offmesh_seg {
        let start_a = [r.f32()?, r.f32()?, r.f32()?];
        let start_b = [r.f32()?, r.f32()?, r.f32()?];
        let end_a = [r.f32()?, r.f32()?, r.f32()?];
        let end_b = [r.f32()?, r.f32()?, r.f32()?];
        let rad = r.f32()?;
        let first_poly = r.u16()?;
        let npolys = r.u8()?;
        let flags = r.u8()?;
        let user_id = r.u32()?;
        off_mesh_segs.push(OffMeshSegmentConnection { start_a, end_a, start_b, end_b, rad, user_id, first_poly, npolys, flags });
    }

    let mut clusters = Vec::with_capacity(pre_cluster);
    for _ in 0..pre_cluster {
        clusters.push(NavCluster { center: [r.f32()?, r.f32()?, r.f32()?] });
    }

    let mut poly_clusters = Vec::with_capacity(pre_dmesh);
    for _ in 0..pre_dmesh {
        poly_clusters.push(r.u16()?);
    }

    Ok(CookedTile {
        tile_ref,
        data_size,
        header,
        verts,
        polys,
        detail_meshes,
        detail_verts,
        detail_tris,
        bv_tree,
        off_mesh_cons,
        off_mesh_segs,
        clusters,
        poly_clusters,
    })
}

fn write_cooked_tile(w: &mut Writer, t: &CookedTile) {
    let h = &t.header;
    for c in [
        h.vert_count,
        h.poly_count,
        h.max_link_count,
        h.detail_mesh_count,
        h.detail_vert_count,
        h.detail_tri_count,
        h.bv_node_count,
        h.off_mesh_con_count,
        h.off_mesh_seg_con_count,
        h.cluster_count,
    ] {
        w.i32(c);
    }

    w.i32(h.magic);
    w.i32(h.version);
    w.i32(h.x);
    w.i32(h.y);
    w.i32(h.layer);
    w.u32(h.user_id);
    w.i32(h.poly_count);
    w.i32(h.vert_count);
    w.i32(h.max_link_count);
    w.i32(h.detail_mesh_count);
    w.i32(h.detail_vert_count);
    w.i32(h.detail_tri_count);
    w.i32(h.bv_node_count);
    w.i32(h.off_mesh_con_count);
    w.i32(h.off_mesh_base);
    w.f32(h.walkable_height);
    w.f32(h.walkable_radius);
    w.f32(h.walkable_climb);
    for c in h.bmin {
        w.f32(c);
    }
    for c in h.bmax {
        w.f32(c);
    }
    w.f32(h.bv_quant_factor);
    w.i32(h.cluster_count);
    w.i32(h.off_mesh_seg_con_count);
    w.i32(h.off_mesh_seg_poly_base);
    w.i32(h.off_mesh_seg_vert_base);

    for v in &t.verts {
        w.f32(v[0]);
        w.f32(v[1]);
        w.f32(v[2]);
    }
    for p in &t.polys {
        w.u32(p.first_link);
        for v in p.verts {
            w.u16(v);
        }
        for n in p.neis {
            w.u16(n);
        }
        w.u16(p.flags);
        w.u8(p.vert_count);
        w.u8(p.area_and_type);
    }
    for dm in &t.detail_meshes {
        w.u32(dm.vert_base);
        w.u32(dm.tri_base);
        w.u8(dm.vert_count);
        w.u8(dm.tri_count);
    }
    for dv in &t.detail_verts {
        w.f32(dv[0]);
        w.f32(dv[1]);
        w.f32(dv[2]);
    }
    for dt in &t.detail_tris {
        w.bytes(dt);
    }
    for bv in &t.bv_tree {
        for c in bv.bmin {
            w.u16(c);
        }
        for c in bv.bmax {
            w.u16(c);
        }
        w.i32(bv.i);
    }
    for c in &t.off_mesh_cons {
        for v in c.start {
            w.f32(v);
        }
        for v in c.end {
            w.f32(v);
        }
        w.f32(c.rad);
        w.u16(c.poly);
        w.u8(c.flags);
        w.u8(c.side);
        w.u32(c.user_id);
    }
    for s in &t.off_mesh_segs {
        for v in s.start_a {
            w.f32(v);
        }
        for v in s.start_b {
            w.f32(v);
        }
        for v in s.end_a {
            w.f32(v);
        }
        for v in s.end_b {
            w.f32(v);
        }
        w.f32(s.rad);
        w.u16(s.first_poly);
        w.u8(s.npolys);
        w.u8(s.flags);
        w.u32(s.user_id);
    }
    for cl in &t.clusters {
        w.f32(cl.center[0]);
        w.f32(cl.center[1]);
        w.f32(cl.center[2]);
    }
    for &pc in &t.poly_clusters {
        w.u16(pc);
    }
}

/// Runtime tile inside [`NavMesh`], with reconstructed internal/external/off-mesh links.
#[derive(Clone, Debug)]
pub struct NavMeshTile {
    pub salt: u32,
    pub tile_index: u32,
    pub header: MeshHeader,
    pub verts: Vec<[f32; 3]>,
    pub polys: Vec<NavPoly>,
    pub links: Vec<NavLink>,
    pub detail_meshes: Vec<PolyDetail>,
    pub detail_verts: Vec<[f32; 3]>,
    pub detail_tris: Vec<[u8; 4]>,
    pub bv_tree: Vec<BvNode>,
    pub off_mesh_cons: Vec<OffMeshConnection>,
    pub off_mesh_segs: Vec<OffMeshSegmentConnection>,
    pub clusters: Vec<NavCluster>,
    pub poly_clusters: Vec<u16>,
}

impl NavMeshTile {
    /// Approximate heap memory occupied by this tile in bytes.
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.verts.len() * std::mem::size_of::<[f32; 3]>()
            + self.polys.len() * std::mem::size_of::<NavPoly>()
            + self.links.len() * std::mem::size_of::<NavLink>()
            + self.detail_meshes.len() * std::mem::size_of::<PolyDetail>()
            + self.detail_verts.len() * std::mem::size_of::<[f32; 3]>()
            + self.detail_tris.len() * std::mem::size_of::<[u8; 4]>()
            + self.bv_tree.len() * std::mem::size_of::<BvNode>()
            + self.off_mesh_cons.len() * std::mem::size_of::<OffMeshConnection>()
            + self.off_mesh_segs.len() * std::mem::size_of::<OffMeshSegmentConnection>()
            + self.clusters.len() * std::mem::size_of::<NavCluster>()
            + self.poly_clusters.len() * std::mem::size_of::<u16>()
    }

    #[inline]
    pub fn poly_center_recast(&self, poly_idx: usize) -> [f32; 3] {
        let p = &self.polys[poly_idx];
        let nv = usize::from(p.vert_count).min(DT_VERTS_PER_POLYGON);
        if nv == 0 {
            return [0.0; 3];
        }
        let mut c = [0.0f32; 3];
        for i in 0..nv {
            let v = self.verts[usize::from(p.verts[i])];
            c[0] += v[0];
            c[1] += v[1];
            c[2] += v[2];
        }
        let inv = 1.0 / (nv as f32);
        [c[0] * inv, c[1] * inv, c[2] * inv]
    }
}

/// Queryable multi-tile Detour navigation mesh (`dtNavMesh`).
#[derive(Clone, Debug)]
pub struct NavMesh {
    pub params: NavMeshParams,
    pub props: RecastNavMeshProps,
    poly_bits: u32,
    tile_bits: u32,
    poly_mask: u64,
    tile_mask: u64,
    pub tiles: Vec<NavMeshTile>,
    grid: HashMap<(i32, i32), Vec<usize>>,
}

impl NavMesh {
    /// Builds a queryable [`NavMesh`] from parsed cooked Recast data, reconstructing internal,
    /// cross-tile external, and off-mesh links.
    pub fn from_recast_data(data: RecastNavMeshData) -> Self {
        let poly_bits = ilog2_ceil(data.params.max_polys.max(1) as u32).clamp(1, 31);
        let tile_bits = ilog2_ceil(data.params.max_tiles.max(1) as u32).clamp(1, 63 - poly_bits);
        let mut mesh = Self {
            params: data.params,
            props: data.props,
            poly_bits,
            tile_bits,
            poly_mask: (1u64 << poly_bits) - 1,
            tile_mask: (1u64 << tile_bits) - 1,
            tiles: Vec::with_capacity(data.tiles.len()),
            grid: HashMap::new(),
        };
        for cooked in data.tiles {
            mesh.add_cooked_tile(cooked);
        }
        mesh
    }

    /// Loads a [`NavMesh`] directly from a cooked `.umap` package's first `ARecastNavMesh` export.
    pub fn from_umap_bytes(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self::from_recast_data(RecastNavMeshData::read_from_package(bytes)?))
    }

    /// Loads a [`NavMesh`] from a raw `ARecastNavMesh` native byte slice.
    pub fn from_native_bytes(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self::from_recast_data(RecastNavMeshData::read_native(bytes)?))
    }

    /// Adds a single cooked tile and links it to all already-present neighboring tiles.
    pub fn add_cooked_tile(&mut self, cooked: CookedTile) -> usize {
        let tile_idx = self.tiles.len();
        let mut polys = cooked.polys;
        for p in &mut polys {
            p.first_link = DT_NULL_LINK;
        }
        let tile = NavMeshTile {
            salt: 1,
            tile_index: tile_idx as u32,
            header: cooked.header,
            verts: cooked.verts,
            polys,
            links: Vec::with_capacity(cooked.header.max_link_count.max(0) as usize),
            detail_meshes: cooked.detail_meshes,
            detail_verts: cooked.detail_verts,
            detail_tris: cooked.detail_tris,
            bv_tree: cooked.bv_tree,
            off_mesh_cons: cooked.off_mesh_cons,
            off_mesh_segs: cooked.off_mesh_segs,
            clusters: cooked.clusters,
            poly_clusters: cooked.poly_clusters,
        };
        let (tx, ty) = (tile.header.x, tile.header.y);
        self.tiles.push(tile);
        self.grid.entry((tx, ty)).or_default().push(tile_idx);

        self.connect_int_links(tile_idx);
        self.base_off_mesh_links(tile_idx);

        // Connect to tiles at the same (x, y) (stacked layers) and 4-connected cardinal neighbors.
        let same_cell: Vec<usize> = self.grid.get(&(tx, ty)).cloned().unwrap_or_default();
        for other in same_cell {
            if other != tile_idx {
                self.connect_ext_links(tile_idx, other, -1);
                self.connect_ext_links(other, tile_idx, -1);
                self.connect_ext_off_mesh_links(tile_idx, other, -1);
                self.connect_ext_off_mesh_links(other, tile_idx, -1);
            }
        }
        // Detour side indices: 0 = +X, 2 = +Z, 4 = -X, 6 = -Z.
        const DIRS: [(i32, i32, i32, i32); 4] = [(1, 0, 0, 4), (0, 1, 2, 6), (-1, 0, 4, 0), (0, -1, 6, 2)];
        for (dx, dy, side, opp) in DIRS {
            let neighbors: Vec<usize> = self.grid.get(&(tx + dx, ty + dy)).cloned().unwrap_or_default();
            for other in neighbors {
                self.connect_ext_links(tile_idx, other, side);
                self.connect_ext_links(other, tile_idx, opp);
                self.connect_ext_off_mesh_links(tile_idx, other, side);
                self.connect_ext_off_mesh_links(other, tile_idx, opp);
            }
        }
        tile_idx
    }

    #[inline]
    pub fn encode_poly_ref(&self, salt: u32, tile_idx: u32, poly_idx: u32) -> PolyRef {
        ((u64::from(salt)) << (self.poly_bits + self.tile_bits))
            | ((u64::from(tile_idx) & self.tile_mask) << self.poly_bits)
            | (u64::from(poly_idx) & self.poly_mask)
    }

    #[inline]
    pub fn decode_poly_ref(&self, r: PolyRef) -> (u32, usize, usize) {
        let poly_idx = (r & self.poly_mask) as usize;
        let tile_idx = ((r >> self.poly_bits) & self.tile_mask) as usize;
        let salt = (r >> (self.poly_bits + self.tile_bits)) as u32;
        (salt, tile_idx, poly_idx)
    }

    #[inline]
    pub fn get_tile_and_poly(&self, r: PolyRef) -> Option<(&NavMeshTile, &NavPoly, usize)> {
        if r == 0 {
            return None;
        }
        let (salt, tile_idx, poly_idx) = self.decode_poly_ref(r);
        let tile = self.tiles.get(tile_idx)?;
        if tile.salt != salt {
            return None;
        }
        let poly = tile.polys.get(poly_idx)?;
        Some((tile, poly, poly_idx))
    }

    /// Computes tile grid coordinates `(tx, ty)` for a Recast position.
    #[inline]
    pub fn calc_tile_loc(&self, pos: [f32; 3]) -> (i32, i32) {
        let tx = ((pos[0] - self.params.orig[0]) / self.params.tile_width).floor() as i32;
        let ty = ((pos[2] - self.params.orig[2]) / self.params.tile_height).floor() as i32;
        (tx, ty)
    }

    /// Returns all tile indices overlapping the Recast XZ AABB `[bmin, bmax]`.
    pub fn tiles_in_bounds(&self, bmin: [f32; 3], bmax: [f32; 3]) -> Vec<usize> {
        let (min_x, min_y) = self.calc_tile_loc(bmin);
        let (max_x, max_y) = self.calc_tile_loc(bmax);
        let mut out = Vec::new();
        for ty in min_y..=max_y {
            for tx in min_x..=max_x {
                if let Some(list) = self.grid.get(&(tx, ty)) {
                    out.extend_from_slice(list);
                }
            }
        }
        out
    }

    /// Total heap memory used by all loaded tiles and the tile grid index.
    pub fn memory_bytes(&self) -> usize {
        let tile_bytes: usize = self.tiles.iter().map(NavMeshTile::memory_bytes).sum();
        let grid_bytes = self.grid.capacity() * (std::mem::size_of::<(i32, i32)>() + std::mem::size_of::<Vec<usize>>())
            + self.grid.values().map(|v| v.capacity() * std::mem::size_of::<usize>()).sum::<usize>();
        std::mem::size_of::<Self>() + tile_bytes + grid_bytes
    }

    pub fn total_polys(&self) -> usize {
        self.tiles.iter().map(|t| t.polys.len()).sum()
    }

    pub fn total_links(&self) -> usize {
        self.tiles.iter().map(|t| t.links.len()).sum()
    }

    fn push_link(&mut self, tile_idx: usize, poly_idx: usize, target: PolyRef, edge: u8, side: u8, bmin: u8, bmax: u8) {
        let tile = &mut self.tiles[tile_idx];
        let link_idx = tile.links.len() as u32;
        let prev = tile.polys[poly_idx].first_link;
        tile.links.push(NavLink { target, next: prev, edge, side, bmin, bmax });
        tile.polys[poly_idx].first_link = link_idx;
    }

    fn connect_int_links(&mut self, tile_idx: usize) {
        let salt = self.tiles[tile_idx].salt;
        let poly_count = self.tiles[tile_idx].polys.len();
        for i in 0..poly_count {
            let (poly_type, vert_count, neis) = {
                let p = &self.tiles[tile_idx].polys[i];
                (p.poly_type(), usize::from(p.vert_count).min(DT_VERTS_PER_POLYGON), p.neis)
            };
            if poly_type != DT_POLYTYPE_GROUND {
                continue;
            }
            for j in (0..vert_count).rev() {
                let nei = neis[j];
                if nei == 0 || (nei & DT_EXT_LINK) != 0 {
                    continue;
                }
                let nei_idx = usize::from(nei - 1);
                if nei_idx < poly_count {
                    let target = self.encode_poly_ref(salt, tile_idx as u32, nei_idx as u32);
                    self.push_link(tile_idx, i, target, j as u8, 0xFF, 0, 255);
                }
            }
        }
    }

    fn base_off_mesh_links(&mut self, tile_idx: usize) {
        let cons = self.tiles[tile_idx].off_mesh_cons.clone();
        let salt = self.tiles[tile_idx].salt;
        for con in cons {
            let con_poly = usize::from(con.poly);
            if con_poly >= self.tiles[tile_idx].polys.len() {
                continue;
            }
            let ext = [con.rad, self.tiles[tile_idx].header.walkable_climb, con.rad];
            if let Some(start_ref) = self.find_nearest_ground_poly_in_tile(tile_idx, con.start, ext) {
                let (_, _, start_poly_idx) = self.decode_poly_ref(start_ref);
                let con_ref = self.encode_poly_ref(salt, tile_idx as u32, con_poly as u32);
                self.push_link(tile_idx, start_poly_idx, con_ref, 0xFF, 0xFF, 0, 0);
                self.push_link(tile_idx, con_poly, start_ref, 0, 0xFF, 0, 0);
            }
            if con.side == 0xFF
                && let Some(end_ref) = self.find_nearest_ground_poly_in_tile(tile_idx, con.end, ext)
            {
                let (_, _, end_poly_idx) = self.decode_poly_ref(end_ref);
                let con_ref = self.encode_poly_ref(salt, tile_idx as u32, con_poly as u32);
                self.push_link(tile_idx, con_poly, end_ref, 1, 0xFF, 0, 0);
                if con.is_bidirectional() {
                    self.push_link(tile_idx, end_poly_idx, con_ref, 0xFF, 0xFF, 0, 0);
                }
            }
        }
    }

    fn connect_ext_off_mesh_links(&mut self, tile_idx: usize, target_idx: usize, side: i32) {
        let cons = self.tiles[tile_idx].off_mesh_cons.clone();
        let salt = self.tiles[tile_idx].salt;
        let opp_side = if side == -1 { 0xFF } else { ((side + 4) & 7) as u8 };
        for con in cons {
            if side != -1 && i32::from(con.side) != side {
                continue;
            }
            let con_poly = usize::from(con.poly);
            if con_poly >= self.tiles[tile_idx].polys.len() {
                continue;
            }
            let ext = [con.rad, self.tiles[tile_idx].header.walkable_climb, con.rad];
            if let Some(end_ref) = self.find_nearest_ground_poly_in_tile(target_idx, con.end, ext) {
                let (_, _, end_poly_idx) = self.decode_poly_ref(end_ref);
                let con_ref = self.encode_poly_ref(salt, tile_idx as u32, con_poly as u32);
                self.push_link(tile_idx, con_poly, end_ref, 1, con.side, 0, 0);
                if con.is_bidirectional() {
                    self.push_link(target_idx, end_poly_idx, con_ref, 0xFF, opp_side, 0, 0);
                }
            }
        }
    }

    fn connect_ext_links(&mut self, tile_idx: usize, target_idx: usize, side: i32) {
        let poly_count = self.tiles[tile_idx].polys.len();
        let mut to_add: Vec<(usize, PolyRef, u8, u8, u8, u8)> = Vec::new();
        let tile = &self.tiles[tile_idx];
        let target = &self.tiles[target_idx];
        let climb = tile.header.walkable_climb.max(target.header.walkable_climb);
        for i in 0..poly_count {
            let poly = &tile.polys[i];
            if poly.poly_type() != DT_POLYTYPE_GROUND {
                continue;
            }
            let nv = usize::from(poly.vert_count).min(DT_VERTS_PER_POLYGON);
            for j in 0..nv {
                if poly.neis[j] & DT_EXT_LINK == 0 {
                    continue;
                }
                let dir = (poly.neis[j] & 0xFF) as i32;
                if side != -1 && dir != side {
                    continue;
                }
                let va = tile.verts[usize::from(poly.verts[j])];
                let vb = tile.verts[usize::from(poly.verts[(j + 1) % nv])];
                let conns = find_connecting_polys(self, va, vb, target, opposite_side(dir), climb);
                for (nei_ref, tmin, tmax) in conns {
                    let bmin = (tmin.clamp(0.0, 1.0) * 255.0).round() as u8;
                    let bmax = (tmax.clamp(0.0, 1.0) * 255.0).round() as u8;
                    to_add.push((i, nei_ref, j as u8, dir as u8, bmin, bmax));
                }
            }
        }
        for (poly_idx, nei_ref, edge, s, bmin, bmax) in to_add {
            self.push_link(tile_idx, poly_idx, nei_ref, edge, s, bmin, bmax);
        }
    }

    fn find_nearest_ground_poly_in_tile(&self, tile_idx: usize, center: [f32; 3], ext: [f32; 3]) -> Option<PolyRef> {
        let tile = &self.tiles[tile_idx];
        let mut best_ref = None;
        let mut best_d = f32::MAX;
        for (i, poly) in tile.polys.iter().enumerate() {
            if poly.poly_type() != DT_POLYTYPE_GROUND {
                continue;
            }
            let closest = closest_point_on_poly_in_tile(tile, i, center);
            if (closest[0] - center[0]).abs() > ext[0]
                || (closest[1] - center[1]).abs() > ext[1]
                || (closest[2] - center[2]).abs() > ext[2]
            {
                continue;
            }
            let d = dist_sq_3d(center, closest);
            if d < best_d {
                best_d = d;
                best_ref = Some(self.encode_poly_ref(tile.salt, tile.tile_index, i as u32));
            }
        }
        best_ref
    }
}

#[inline]
fn opposite_side(side: i32) -> i32 {
    if side == 0xFF { 0xFF } else { (side + 4) & 7 }
}

/// Projects `va..vb` onto the shared boundary axis `in_side` (`0/+X, 2/+Z, 4/-X, 6/-Z`) and finds
/// overlapping portal edges in `target`.
fn find_connecting_polys(
    mesh: &NavMesh,
    va: [f32; 3],
    vb: [f32; 3],
    target: &NavMeshTile,
    target_side: i32,
    climb: f32,
) -> Vec<(PolyRef, f32, f32)> {
    let (amin, amax, ay_min, ay_max, axis) = calc_slab_end_points(va, vb, target_side);
    let mut out = Vec::new();
    let eps = 0.01f32;
    for (i, poly) in target.polys.iter().enumerate() {
        if poly.poly_type() != DT_POLYTYPE_GROUND {
            continue;
        }
        let nv = usize::from(poly.vert_count).min(DT_VERTS_PER_POLYGON);
        for j in 0..nv {
            if poly.neis[j] & DT_EXT_LINK == 0 {
                continue;
            }
            let dir = (poly.neis[j] & 0xFF) as i32;
            if target_side != 0xFF && dir != target_side {
                continue;
            }
            let vc = target.verts[usize::from(poly.verts[j])];
            let vd = target.verts[usize::from(poly.verts[(j + 1) % nv])];
            let (bmin, bmax, by_min, by_max, _) = calc_slab_end_points(vc, vd, target_side);

            // Check perpendicular alignment along the shared tile border.
            let perp_a = if axis == 0 { (va[0] + vb[0]) * 0.5 } else { (va[2] + vb[2]) * 0.5 };
            let perp_b = if axis == 0 { (vc[0] + vd[0]) * 0.5 } else { (vc[2] + vd[2]) * 0.5 };
            if (perp_a - perp_b).abs() > climb.max(5.0) {
                continue;
            }
            // Check Y overlap within walkable climb.
            if ay_max + climb < by_min || by_max + climb < ay_min {
                continue;
            }
            // Check 1D portal overlap along the border axis.
            let ov_min = amin.max(bmin);
            let ov_max = amax.min(bmax);
            if ov_max - ov_min <= eps {
                continue;
            }
            let (a0, a1) = if axis == 0 { (va[2], vb[2]) } else { (va[0], vb[0]) };
            let denom = a1 - a0;
            let (tmin, tmax) = if denom.abs() > 1e-6 {
                let u0 = ((ov_min - a0) / denom).clamp(0.0, 1.0);
                let u1 = ((ov_max - a0) / denom).clamp(0.0, 1.0);
                (u0.min(u1), u0.max(u1))
            } else {
                (0.0, 1.0)
            };
            out.push((mesh.encode_poly_ref(target.salt, target.tile_index, i as u32), tmin, tmax));
            break;
        }
    }
    out
}

/// Returns `(slab_min, slab_max, y_min, y_max, border_axis)` where `border_axis == 0` means X-border
/// (portal runs along Z) and `border_axis == 2` means Z-border (portal runs along X).
fn calc_slab_end_points(va: [f32; 3], vb: [f32; 3], side: i32) -> (f32, f32, f32, f32, usize) {
    let (s0, s1, axis) = if side == 0 || side == 4 {
        (va[2], vb[2], 0)
    } else if side == 2 || side == 6 {
        (va[0], vb[0], 2)
    } else if (va[0] - vb[0]).abs() < (va[2] - vb[2]).abs() {
        (va[2], vb[2], 0)
    } else {
        (va[0], vb[0], 2)
    };
    (s0.min(s1), s0.max(s1), va[1].min(vb[1]), va[1].max(vb[1]), axis)
}

/// Closest point on a polygon inside `tile` in Recast coordinates, using detail triangles for height.
pub fn closest_point_on_poly_in_tile(tile: &NavMeshTile, poly_idx: usize, pos: [f32; 3]) -> [f32; 3] {
    let poly = &tile.polys[poly_idx];
    let nv = usize::from(poly.vert_count).min(DT_VERTS_PER_POLYGON);
    if nv == 0 {
        return pos;
    }
    if poly.is_offmesh() {
        let v0 = tile.verts[usize::from(poly.verts[0])];
        let v1 = tile.verts[usize::from(poly.verts[1])];
        let (_, t) = dist_pt_seg_sq_xz(pos, v0, v1);
        return [v0[0] + (v1[0] - v0[0]) * t, v0[1] + (v1[1] - v0[1]) * t, v0[2] + (v1[2] - v0[2]) * t];
    }

    let mut verts = [[0.0f32; 3]; DT_VERTS_PER_POLYGON];
    for i in 0..nv {
        verts[i] = tile.verts[usize::from(poly.verts[i])];
    }

    let mut inside = true;
    let mut best_d = f32::MAX;
    let mut closest = pos;
    for i in 0..nv {
        let a = verts[i];
        let b = verts[(i + 1) % nv];
        // Detour polygons are clockwise in XZ when viewed from +Y (or CCW in standard math):
        // check both winding orientations consistently via signed cross product.
        let cross = (b[0] - a[0]) * (pos[2] - a[2]) - (b[2] - a[2]) * (pos[0] - a[0]);
        if cross < -1e-4 {
            inside = false;
        }
        let (d, t) = dist_pt_seg_sq_xz(pos, a, b);
        if d < best_d {
            best_d = d;
            closest = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
        }
    }
    if !inside {
        // Also check opposite winding in case a tile uses CCW XZ polygons.
        let mut inside_ccw = true;
        for i in 0..nv {
            let a = verts[i];
            let b = verts[(i + 1) % nv];
            let cross = (b[0] - a[0]) * (pos[2] - a[2]) - (b[2] - a[2]) * (pos[0] - a[0]);
            if cross > 1e-4 {
                inside_ccw = false;
                break;
            }
        }
        inside = inside_ccw;
    }

    if inside {
        let mut out = pos;
        if let Some(h) = get_poly_height(tile, poly_idx, pos) {
            out[1] = h;
        } else {
            out[1] = verts[..nv].iter().map(|v| v[1]).sum::<f32>() / (nv as f32);
        }
        out
    } else {
        closest
    }
}

/// Evaluates exact polygon surface height at `(pos[0], pos[2])` via the detail triangle mesh.
pub fn get_poly_height(tile: &NavMeshTile, poly_idx: usize, pos: [f32; 3]) -> Option<f32> {
    let poly = &tile.polys[poly_idx];
    let nv = usize::from(poly.vert_count).min(DT_VERTS_PER_POLYGON);
    if nv < 3 {
        return None;
    }
    if let Some(pd) = tile.detail_meshes.get(poly_idx) {
        let tri_base = pd.tri_base as usize;
        let tri_count = usize::from(pd.tri_count);
        for t in 0..tri_count {
            let Some(tri) = tile.detail_tris.get(tri_base + t) else { break };
            let mut tv = [[0.0f32; 3]; 3];
            for k in 0..3 {
                let idx = usize::from(tri[k]);
                tv[k] = if idx < nv {
                    tile.verts[usize::from(poly.verts[idx])]
                } else {
                    let dv_idx = pd.vert_base as usize + (idx - nv);
                    *tile.detail_verts.get(dv_idx)?
                };
            }
            if let Some(h) = closest_height_point_triangle(pos, tv[0], tv[1], tv[2]) {
                return Some(h);
            }
        }
    }
    // Fallback: fan-triangulate the convex polygon.
    let v0 = tile.verts[usize::from(poly.verts[0])];
    for i in 1..(nv - 1) {
        let v1 = tile.verts[usize::from(poly.verts[i])];
        let v2 = tile.verts[usize::from(poly.verts[i + 1])];
        if let Some(h) = closest_height_point_triangle(pos, v0, v1, v2) {
            return Some(h);
        }
    }
    None
}

fn closest_height_point_triangle(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f32> {
    let v0 = [c[0] - a[0], c[2] - a[2]];
    let v1 = [b[0] - a[0], b[2] - a[2]];
    let v2 = [p[0] - a[0], p[2] - a[2]];
    let dot00 = v0[0] * v0[0] + v0[1] * v0[1];
    let dot01 = v0[0] * v1[0] + v0[1] * v1[1];
    let dot02 = v0[0] * v2[0] + v0[1] * v2[1];
    let dot11 = v1[0] * v1[0] + v1[1] * v1[1];
    let dot12 = v1[0] * v2[0] + v1[1] * v2[1];
    let denom = dot00 * dot11 - dot01 * dot01;
    if denom.abs() < 1e-8 {
        return None;
    }
    let inv = 1.0 / denom;
    let u = (dot11 * dot02 - dot01 * dot12) * inv;
    let v = (dot00 * dot12 - dot01 * dot02) * inv;
    let eps = -1e-4;
    if u >= eps && v >= eps && (u + v) <= 1.0 + 1e-4 {
        Some(a[1] + v * (b[1] - a[1]) + u * (c[1] - a[1]))
    } else {
        None
    }
}

fn ilog2_ceil(v: u32) -> u32 {
    if v <= 1 { 1 } else { 32 - (v - 1).leading_zeros() }
}

/// Helper for constructing valid cooked Recast tiles (with BVTree, detail meshes, external border
/// flags, and optional off-mesh connections) for tests, benchmarks, and dynamic runtime navmeshes.
pub struct TileBuilder {
    pub x: i32,
    pub y: i32,
    pub layer: i32,
    pub walkable_height: f32,
    pub walkable_radius: f32,
    pub walkable_climb: f32,
    pub verts: Vec<[f32; 3]>,
    pub polys: Vec<NavPoly>,
    pub off_mesh_cons: Vec<OffMeshConnection>,
}

impl TileBuilder {
    pub fn new(x: i32, y: i32, layer: i32) -> Self {
        Self {
            x,
            y,
            layer,
            walkable_height: 144.0,
            walkable_radius: 34.0,
            walkable_climb: 35.0,
            verts: Vec::new(),
            polys: Vec::new(),
            off_mesh_cons: Vec::new(),
        }
    }

    pub fn add_vert(&mut self, v: [f32; 3]) -> u16 {
        let idx = self.verts.len() as u16;
        self.verts.push(v);
        idx
    }

    /// Adds a convex ground polygon (3..=6 vertices) with `neis` (0 = wall, `1..=N` = 1-based local
    /// neighbor, `DT_EXT_LINK | side` = cross-tile portal edge).
    pub fn add_poly(&mut self, verts: &[u16], neis: &[u16], flags: u16, area: u8) -> usize {
        assert!((3..=DT_VERTS_PER_POLYGON).contains(&verts.len()));
        let mut p = NavPoly { first_link: DT_NULL_LINK, flags, vert_count: verts.len() as u8, ..Default::default() };
        p.set_area_and_type(area, DT_POLYTYPE_GROUND);
        for (i, &v) in verts.iter().enumerate() {
            p.verts[i] = v;
        }
        for (i, &n) in neis.iter().enumerate().take(verts.len()) {
            p.neis[i] = n;
        }
        let idx = self.polys.len();
        self.polys.push(p);
        idx
    }

    /// Adds a point-to-point off-mesh connection (e.g., cliff jump / bridge link).
    pub fn add_off_mesh_con(&mut self, start: [f32; 3], end: [f32; 3], rad: f32, flags: u16, area: u8, bidir: bool, side: u8) {
        let v0 = self.add_vert(start);
        let v1 = self.add_vert(end);
        let mut p = NavPoly { first_link: DT_NULL_LINK, flags, vert_count: 2, ..Default::default() };
        p.verts[0] = v0;
        p.verts[1] = v1;
        p.set_area_and_type(area, DT_POLYTYPE_OFFMESH_POINT);
        let poly_idx = self.polys.len() as u16;
        self.polys.push(p);
        self.off_mesh_cons.push(OffMeshConnection {
            start,
            end,
            rad,
            user_id: self.off_mesh_cons.len() as u32 + 1,
            poly: poly_idx,
            flags: if bidir { DT_OFFMESH_CON_BIDIR } else { 0 },
            side,
        });
    }

    /// Builds a regular grid of walkable quads spanning `[origin_x..origin_x+cols*cell, y, origin_z..origin_z+rows*cell]`.
    /// Optional `blocked(col, row)` callback omits obstacle cells; border edges are tagged with `DT_EXT_LINK | side`.
    pub fn build_grid(
        tx: i32,
        ty: i32,
        origin_x: f32,
        origin_z: f32,
        height_fn: impl Fn(f32, f32) -> f32,
        cols: usize,
        rows: usize,
        cell_size: f32,
        blocked: impl Fn(usize, usize) -> bool,
    ) -> CookedTile {
        let mut b = Self::new(tx, ty, 0);
        // Create (cols+1) x (rows+1) grid vertices.
        for r in 0..=rows {
            for c in 0..=cols {
                let x = origin_x + (c as f32) * cell_size;
                let z = origin_z + (r as f32) * cell_size;
                b.add_vert([x, height_fn(x, z), z]);
            }
        }
        let mut cell_to_poly = vec![None::<u16>; cols * rows];
        let mut cells = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                if !blocked(c, r) {
                    let pid = (cells.len() + 1) as u16;
                    cell_to_poly[r * cols + c] = Some(pid);
                    cells.push((c, r));
                }
            }
        }
        let stride = (cols + 1) as u16;
        for (c, r) in cells {
            let v00 = (r as u16) * stride + (c as u16);
            let v10 = v00 + 1;
            let v11 = v00 + stride + 1;
            let v01 = v00 + stride;
            // Edges: 0=(v00->v10, -Z side 6), 1=(v10->v11, +X side 0), 2=(v11->v01, +Z side 2), 3=(v01->v00, -X side 4).
            let n_neg_z = if r == 0 { DT_EXT_LINK | 6 } else { cell_to_poly[(r - 1) * cols + c].unwrap_or(0) };
            let n_pos_x = if c + 1 == cols { DT_EXT_LINK | 0 } else { cell_to_poly[r * cols + (c + 1)].unwrap_or(0) };
            let n_pos_z = if r + 1 == rows { DT_EXT_LINK | 2 } else { cell_to_poly[(r + 1) * cols + c].unwrap_or(0) };
            let n_neg_x = if c == 0 { DT_EXT_LINK | 4 } else { cell_to_poly[r * cols + (c - 1)].unwrap_or(0) };
            b.add_poly(&[v00, v10, v11, v01], &[n_neg_z, n_pos_x, n_pos_z, n_neg_x], 1, 0);
        }
        b.finish(1)
    }

    pub fn finish(self, tile_ref: TileRef) -> CookedTile {
        let mut bmin = [f32::MAX; 3];
        let mut bmax = [f32::MIN; 3];
        for v in &self.verts {
            for k in 0..3 {
                bmin[k] = bmin[k].min(v[k]);
                bmax[k] = bmax[k].max(v[k]);
            }
        }
        if self.verts.is_empty() {
            bmin = [0.0; 3];
            bmax = [0.0; 3];
        }
        // Slight padding so quantized BV bounds never divide by zero.
        for k in 0..3 {
            if (bmax[k] - bmin[k]) < 1.0 {
                bmax[k] = bmin[k] + 1.0;
            }
        }
        let max_extent = (bmax[0] - bmin[0]).max(bmax[1] - bmin[1]).max(bmax[2] - bmin[2]);
        let bv_quant_factor = 65535.0 / max_extent;

        let ground_count = self.polys.iter().filter(|p| !p.is_offmesh()).count();
        let mut detail_meshes = Vec::with_capacity(ground_count);
        let mut detail_tris = Vec::new();
        for p in self.polys.iter().take(ground_count) {
            let nv = usize::from(p.vert_count);
            let tri_base = detail_tris.len() as u32;
            let tri_count = nv.saturating_sub(2);
            for i in 1..(nv.saturating_sub(1)) {
                detail_tris.push([0, i as u8, (i + 1) as u8, 0]);
            }
            detail_meshes.push(PolyDetail { vert_base: 0, tri_base, vert_count: 0, tri_count: tri_count as u8 });
        }

        let bv_tree = build_bv_tree(&self.verts, &self.polys[..ground_count], bmin, bv_quant_factor);
        let poly_clusters = vec![0u16; ground_count];
        let max_link_count = (self.polys.len() * 6 + self.off_mesh_cons.len() * 2 + 16) as i32;
        let header = MeshHeader {
            magic: DT_NAVMESH_MAGIC,
            version: DT_NAVMESH_VERSION,
            x: self.x,
            y: self.y,
            layer: self.layer,
            user_id: 0,
            poly_count: self.polys.len() as i32,
            vert_count: self.verts.len() as i32,
            max_link_count,
            detail_mesh_count: detail_meshes.len() as i32,
            detail_vert_count: 0,
            detail_tri_count: detail_tris.len() as i32,
            bv_node_count: bv_tree.len() as i32,
            off_mesh_con_count: self.off_mesh_cons.len() as i32,
            off_mesh_base: ground_count as i32,
            walkable_height: self.walkable_height,
            walkable_radius: self.walkable_radius,
            walkable_climb: self.walkable_climb,
            bmin,
            bmax,
            bv_quant_factor,
            cluster_count: usize::from(ground_count > 0) as i32,
            off_mesh_seg_con_count: 0,
            off_mesh_seg_poly_base: self.polys.len() as i32,
            off_mesh_seg_vert_base: self.verts.len() as i32,
        };
        let clusters = if ground_count > 0 {
            vec![NavCluster { center: [(bmin[0] + bmax[0]) * 0.5, (bmin[1] + bmax[1]) * 0.5, (bmin[2] + bmax[2]) * 0.5] }]
        } else {
            Vec::new()
        };
        let data_size = (116
            + self.verts.len() * 12
            + self.polys.len() * 32
            + (max_link_count as usize) * 16
            + detail_meshes.len() * 12
            + detail_tris.len() * 4
            + bv_tree.len() * 16
            + self.off_mesh_cons.len() * 36
            + clusters.len() * 20
            + poly_clusters.len() * 2) as i32;
        CookedTile {
            tile_ref,
            data_size,
            header,
            verts: self.verts,
            polys: self.polys,
            detail_meshes,
            detail_verts: Vec::new(),
            detail_tris,
            bv_tree,
            off_mesh_cons: self.off_mesh_cons,
            off_mesh_segs: Vec::new(),
            clusters,
            poly_clusters,
        }
    }
}

#[derive(Clone, Copy)]
struct BvItem {
    bmin: [u16; 3],
    bmax: [u16; 3],
    poly_idx: i32,
}

fn build_bv_tree(verts: &[[f32; 3]], polys: &[NavPoly], orig: [f32; 3], quant: f32) -> Vec<BvNode> {
    if polys.is_empty() {
        return Vec::new();
    }
    let mut items: Vec<BvItem> = polys
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let nv = usize::from(p.vert_count).min(DT_VERTS_PER_POLYGON);
            let mut mn = [f32::MAX; 3];
            let mut mx = [f32::MIN; 3];
            for k in 0..nv {
                let v = verts[usize::from(p.verts[k])];
                for axis in 0..3 {
                    mn[axis] = mn[axis].min(v[axis]);
                    mx[axis] = mx[axis].max(v[axis]);
                }
            }
            let q = |val: f32, o: f32| -> u16 { ((val - o) * quant).clamp(0.0, 65535.0) as u16 };
            BvItem {
                bmin: [q(mn[0], orig[0]), q(mn[1], orig[1]), q(mn[2], orig[2])],
                bmax: [q(mx[0], orig[0]), q(mx[1], orig[1]), q(mx[2], orig[2])],
                poly_idx: i as i32,
            }
        })
        .collect();
    let mut nodes = Vec::with_capacity(items.len() * 2);
    subdivide_bv(&mut items, &mut nodes);
    nodes
}

fn subdivide_bv(items: &mut [BvItem], nodes: &mut Vec<BvNode>) {
    if items.len() == 1 {
        let it = items[0];
        nodes.push(BvNode { bmin: it.bmin, bmax: it.bmax, i: it.poly_idx });
        return;
    }
    let mut bmin = [u16::MAX; 3];
    let mut bmax = [0u16; 3];
    for it in items.iter() {
        for a in 0..3 {
            bmin[a] = bmin[a].min(it.bmin[a]);
            bmax[a] = bmax[a].max(it.bmax[a]);
        }
    }
    let dx = bmax[0].saturating_sub(bmin[0]);
    let dy = bmax[1].saturating_sub(bmin[1]);
    let dz = bmax[2].saturating_sub(bmin[2]);
    let axis = if dx >= dy && dx >= dz { 0 } else if dy >= dz { 1 } else { 2 };
    items.sort_by_key(|it| (it.bmin[axis], it.poly_idx));
    let mid = items.len() / 2;
    let node_idx = nodes.len();
    nodes.push(BvNode { bmin, bmax, i: 0 });
    subdivide_bv(&mut items[..mid], nodes);
    subdivide_bv(&mut items[mid..], nodes);
    let escape = (nodes.len() - node_idx) as i32;
    nodes[node_idx].i = -escape;
}
