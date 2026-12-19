//! Lossless deterministic binary codec for [`NavMesh`] (version, params, props, all tiles).
//!
//! Little-endian, count-prefixed, tile order preserved; floats stored as raw bits.
//! `tile_grid` is not serialized: it is rebuilt deterministically in tile order on decode,
//! and tile `links`/`first_link` chains are stored verbatim so queries reproduce exactly.
//! Zero external dependencies (std `Read`/`Write` only).

use std::collections::HashMap;
use std::io::{self, Read, Write};

use crate::navmesh::format::{
    DT_VERTS_PER_POLYGON, DtBVNode, DtCluster, DtLink, DtMeshHeader, DtNavMeshParams, DtOffMeshConnection,
    DtOffMeshSegmentConnection, DtPoly, DtPolyDetail, NavMesh, NavMeshActorProps, NavTile, PolyRef,
};

/// Magic identifying an `ark-ai` navmesh cache stream.
pub const NAVMESH_CACHE_MAGIC: &[u8; 8] = b"OANAV001";
/// Current [`NavMesh`] cache stream version.
pub const NAVMESH_CACHE_VERSION: u32 = 1;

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
fn w_i32<W: Write>(w: &mut W, v: i32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_u32<W: Write>(w: &mut W, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_u64<W: Write>(w: &mut W, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}
fn w_f32<W: Write>(w: &mut W, v: f32) -> io::Result<()> {
    w.write_all(&v.to_bits().to_le_bytes())
}
fn w_count<W: Write>(w: &mut W, n: usize) -> io::Result<()> {
    w_u32(w, u32::try_from(n).map_err(|_| invalid("count exceeds u32"))?)
}
fn w_str<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    w_count(w, s.len())?;
    w.write_all(s.as_bytes())
}
fn w_bool<W: Write>(w: &mut W, v: bool) -> io::Result<()> {
    w_u8(w, u8::from(v))
}
fn w_f32n<W: Write, const N: usize>(w: &mut W, a: &[f32; N]) -> io::Result<()> {
    for v in a {
        w_f32(w, *v)?;
    }
    Ok(())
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
    fn i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn count(&mut self) -> io::Result<usize> {
        let n = self.u32()?;
        if n > MAX_COUNT {
            return Err(invalid("count exceeds sanity cap"));
        }
        Ok(n as usize)
    }
    fn str(&mut self) -> io::Result<String> {
        let n = self.count()?;
        let b = self.bytes(n)?;
        String::from_utf8(b).map_err(|_| invalid("invalid utf-8 string"))
    }
    fn bool(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("invalid bool tag")),
        }
    }
    fn f32n<const N: usize>(&mut self) -> io::Result<[f32; N]> {
        let mut a = [0.0f32; N];
        for v in &mut a {
            *v = self.f32()?;
        }
        Ok(a)
    }
}

fn w_params<W: Write>(w: &mut W, p: &DtNavMeshParams) -> io::Result<()> {
    w_f32n(w, &p.orig)?;
    w_f32(w, p.tile_width)?;
    w_f32(w, p.tile_height)?;
    w_i32(w, p.max_tiles)?;
    w_i32(w, p.max_polys)
}
fn r_params<R: Read>(r: &mut Rd<R>) -> io::Result<DtNavMeshParams> {
    Ok(DtNavMeshParams {
        orig: r.f32n()?,
        tile_width: r.f32()?,
        tile_height: r.f32()?,
        max_tiles: r.i32()?,
        max_polys: r.i32()?,
    })
}

fn w_header<W: Write>(w: &mut W, h: &DtMeshHeader) -> io::Result<()> {
    w_i32(w, h.magic)?;
    w_i32(w, h.version)?;
    w_i32(w, h.x)?;
    w_i32(w, h.y)?;
    w_i32(w, h.layer)?;
    w_u32(w, h.user_id)?;
    w_i32(w, h.poly_count)?;
    w_i32(w, h.vert_count)?;
    w_i32(w, h.max_link_count)?;
    w_i32(w, h.detail_mesh_count)?;
    w_i32(w, h.detail_vert_count)?;
    w_i32(w, h.detail_tri_count)?;
    w_i32(w, h.bv_node_count)?;
    w_i32(w, h.off_mesh_con_count)?;
    w_i32(w, h.off_mesh_seg_con_count)?;
    w_i32(w, h.off_mesh_base)?;
    w_i32(w, h.off_mesh_seg_poly_base)?;
    w_i32(w, h.off_mesh_seg_vert_base)?;
    w_f32(w, h.walkable_height)?;
    w_f32(w, h.walkable_radius)?;
    w_f32(w, h.walkable_climb)?;
    w_f32n(w, &h.bmin)?;
    w_f32n(w, &h.bmax)?;
    w_f32(w, h.bv_quant_factor)?;
    w_i32(w, h.cluster_count)
}
fn r_header<R: Read>(r: &mut Rd<R>) -> io::Result<DtMeshHeader> {
    Ok(DtMeshHeader {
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
        off_mesh_seg_con_count: r.i32()?,
        off_mesh_base: r.i32()?,
        off_mesh_seg_poly_base: r.i32()?,
        off_mesh_seg_vert_base: r.i32()?,
        walkable_height: r.f32()?,
        walkable_radius: r.f32()?,
        walkable_climb: r.f32()?,
        bmin: r.f32n()?,
        bmax: r.f32n()?,
        bv_quant_factor: r.f32()?,
        cluster_count: r.i32()?,
    })
}

fn w_tile<W: Write>(w: &mut W, t: &NavTile) -> io::Result<()> {
    w_u64(w, t.tile_ref_raw)?;
    w_i32(w, t.data_size_raw)?;
    w_header(w, &t.header)?;
    w_count(w, t.verts.len())?;
    for v in &t.verts {
        w_f32n(w, v)?;
    }
    w_count(w, t.polys.len())?;
    for p in &t.polys {
        w_u32(w, p.first_link)?;
        for v in p.verts {
            w_u16(w, v)?;
        }
        for n in p.neis {
            w_u16(w, n)?;
        }
        w_u16(w, p.flags)?;
        w_u8(w, p.vert_count)?;
        w_u8(w, p.area_and_type)?;
    }
    w_count(w, t.detail_meshes.len())?;
    for d in &t.detail_meshes {
        w_u32(w, d.vert_base)?;
        w_u32(w, d.tri_base)?;
        w_u8(w, d.vert_count)?;
        w_u8(w, d.tri_count)?;
    }
    w_count(w, t.detail_verts.len())?;
    for v in &t.detail_verts {
        w_f32n(w, v)?;
    }
    w_count(w, t.detail_tris.len())?;
    for tri in &t.detail_tris {
        w.write_all(tri)?;
    }
    w_count(w, t.bv_nodes.len())?;
    for n in &t.bv_nodes {
        for v in n.bmin {
            w_u16(w, v)?;
        }
        for v in n.bmax {
            w_u16(w, v)?;
        }
        w_i32(w, n.i)?;
    }
    w_count(w, t.off_mesh_cons.len())?;
    for c in &t.off_mesh_cons {
        w_f32n(w, &c.pos)?;
        w_f32(w, c.rad)?;
        w_u16(w, c.poly)?;
        w_u8(w, c.flags)?;
        w_u8(w, c.side)?;
        w_u32(w, c.user_id)?;
    }
    w_count(w, t.off_mesh_seg_cons.len())?;
    for c in &t.off_mesh_seg_cons {
        w_f32n(w, &c.start_a)?;
        w_f32n(w, &c.end_a)?;
        w_f32n(w, &c.start_b)?;
        w_f32n(w, &c.end_b)?;
        w_f32(w, c.rad)?;
        w_u16(w, c.first_poly)?;
        w_u8(w, c.npolys)?;
        w_u8(w, c.flags)?;
        w_u32(w, c.user_id)?;
    }
    w_count(w, t.clusters.len())?;
    for c in &t.clusters {
        w_f32n(w, &c.center)?;
    }
    w_count(w, t.poly_clusters.len())?;
    for pc in &t.poly_clusters {
        w_u16(w, *pc)?;
    }
    w_count(w, t.links.len())?;
    for l in &t.links {
        w_u64(w, l.target_ref.0)?;
        w_u32(w, l.next)?;
        w_u8(w, l.edge)?;
        w_u8(w, l.side)?;
        w_u8(w, l.bmin)?;
        w_u8(w, l.bmax)?;
    }
    Ok(())
}

fn r_tile<R: Read>(r: &mut Rd<R>) -> io::Result<NavTile> {
    let tile_ref_raw = r.u64()?;
    let data_size_raw = r.i32()?;
    let header = r_header(r)?;
    let nv = r.count()?;
    let mut verts = Vec::with_capacity(nv);
    for _ in 0..nv {
        verts.push(r.f32n()?);
    }
    let np = r.count()?;
    let mut polys = Vec::with_capacity(np);
    for _ in 0..np {
        let first_link = r.u32()?;
        let mut verts6 = [0u16; DT_VERTS_PER_POLYGON];
        for v in &mut verts6 {
            *v = r.u16()?;
        }
        let mut neis = [0u16; DT_VERTS_PER_POLYGON];
        for n in &mut neis {
            *n = r.u16()?;
        }
        polys.push(DtPoly {
            first_link,
            verts: verts6,
            neis,
            flags: r.u16()?,
            vert_count: r.u8()?,
            area_and_type: r.u8()?,
        });
    }
    let ndm = r.count()?;
    let mut detail_meshes = Vec::with_capacity(ndm);
    for _ in 0..ndm {
        detail_meshes.push(DtPolyDetail {
            vert_base: r.u32()?,
            tri_base: r.u32()?,
            vert_count: r.u8()?,
            tri_count: r.u8()?,
        });
    }
    let ndv = r.count()?;
    let mut detail_verts = Vec::with_capacity(ndv);
    for _ in 0..ndv {
        detail_verts.push(r.f32n()?);
    }
    let ndt = r.count()?;
    let mut detail_tris = Vec::with_capacity(ndt);
    for _ in 0..ndt {
        detail_tris.push(r.fixed()?);
    }
    let nbv = r.count()?;
    let mut bv_nodes = Vec::with_capacity(nbv);
    for _ in 0..nbv {
        let mut bmin = [0u16; 3];
        for v in &mut bmin {
            *v = r.u16()?;
        }
        let mut bmax = [0u16; 3];
        for v in &mut bmax {
            *v = r.u16()?;
        }
        bv_nodes.push(DtBVNode {
            bmin,
            bmax,
            i: r.i32()?,
        });
    }
    let nom = r.count()?;
    let mut off_mesh_cons = Vec::with_capacity(nom);
    for _ in 0..nom {
        off_mesh_cons.push(DtOffMeshConnection {
            pos: r.f32n()?,
            rad: r.f32()?,
            poly: r.u16()?,
            flags: r.u8()?,
            side: r.u8()?,
            user_id: r.u32()?,
        });
    }
    let noms = r.count()?;
    let mut off_mesh_seg_cons = Vec::with_capacity(noms);
    for _ in 0..noms {
        off_mesh_seg_cons.push(DtOffMeshSegmentConnection {
            start_a: r.f32n()?,
            end_a: r.f32n()?,
            start_b: r.f32n()?,
            end_b: r.f32n()?,
            rad: r.f32()?,
            first_poly: r.u16()?,
            npolys: r.u8()?,
            flags: r.u8()?,
            user_id: r.u32()?,
        });
    }
    let ncl = r.count()?;
    let mut clusters = Vec::with_capacity(ncl);
    for _ in 0..ncl {
        clusters.push(DtCluster { center: r.f32n()? });
    }
    let npc = r.count()?;
    let mut poly_clusters = Vec::with_capacity(npc);
    for _ in 0..npc {
        poly_clusters.push(r.u16()?);
    }
    let nl = r.count()?;
    let mut links = Vec::with_capacity(nl);
    for _ in 0..nl {
        links.push(DtLink {
            target_ref: PolyRef(r.u64()?),
            next: r.u32()?,
            edge: r.u8()?,
            side: r.u8()?,
            bmin: r.u8()?,
            bmax: r.u8()?,
        });
    }
    Ok(NavTile {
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
        links,
    })
}

impl NavMesh {
    /// Deterministically encodes this navmesh (version, params, props, all tiles + links).
    pub fn write_to<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(NAVMESH_CACHE_MAGIC)?;
        w_u32(w, NAVMESH_CACHE_VERSION)?;
        w_u32(w, self.navmesh_version)?;
        w_params(w, &self.params)?;
        w_str(w, &self.props.export_name)?;
        w_f32(w, self.props.agent_radius)?;
        w_f32(w, self.props.agent_max_height)?;
        w_bool(w, self.props.is_sidecar)?;
        w_count(w, self.tiles.len())?;
        for t in &self.tiles {
            w_tile(w, t)?;
        }
        Ok(())
    }

    /// Decodes a navmesh written by [`NavMesh::write_to`], rebuilding `tile_grid` in tile order.
    pub fn read_from<R: Read>(r: R) -> io::Result<Self> {
        let mut rd = Rd { r };
        let magic = rd.fixed::<8>()?;
        if magic.as_slice() != NAVMESH_CACHE_MAGIC.as_slice() {
            return Err(invalid("invalid NavMesh cache magic"));
        }
        let version = rd.u32()?;
        if version != NAVMESH_CACHE_VERSION {
            return Err(invalid("unsupported NavMesh cache version"));
        }
        let navmesh_version = rd.u32()?;
        let params = r_params(&mut rd)?;
        let props = NavMeshActorProps {
            export_name: rd.str()?,
            agent_radius: rd.f32()?,
            agent_max_height: rd.f32()?,
            is_sidecar: rd.bool()?,
        };
        let nt = rd.count()?;
        let mut tiles = Vec::with_capacity(nt);
        for _ in 0..nt {
            tiles.push(r_tile(&mut rd)?);
        }
        let mut tile_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (i, t) in tiles.iter().enumerate() {
            tile_grid.entry((t.header.x, t.header.y)).or_default().push(i);
        }
        Ok(Self {
            navmesh_version,
            params,
            props,
            tiles,
            tile_grid,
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
    use crate::math::Vec3;
    use crate::navmesh::{NavQuery, QueryFilter, build_grid_navmesh};

    #[test]
    fn navmesh_cache_round_trip_preserves_queries() {
        let mesh = build_grid_navmesh(
            2,
            2,
            4,
            100.0,
            &[(3, 3)],
            &[([50.0, 10.0, 50.0], [350.0, 10.0, 350.0], true)],
        );
        let bytes = mesh.to_bytes().unwrap();
        let back = NavMesh::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes().unwrap(), bytes, "re-encode must be deterministic");
        assert_eq!(back.tiles.len(), mesh.tiles.len());
        assert_eq!(back.total_polys(), mesh.total_polys());
        assert_eq!(back.navmesh_version, mesh.navmesh_version);
        assert_eq!(back.params, mesh.params);
        let filter = QueryFilter::default();
        let half = Vec3::new(250.0, 250.0, 200.0);
        for p in [
            Vec3::from_recast([50.0, 0.0, 50.0]),
            Vec3::from_recast([350.0, 0.0, 350.0]),
            Vec3::from_recast([200.0, 0.0, 150.0]),
        ] {
            let a = NavQuery::new(&mesh).find_nearest_poly(p, half, &filter);
            let b = NavQuery::new(&back).find_nearest_poly(p, half, &filter);
            assert_eq!(a, b, "nearest poly mismatch at {p:?}");
        }
        let pa = NavQuery::new(&mesh).find_path(
            Vec3::from_recast([50.0, 0.0, 50.0]),
            Vec3::from_recast([350.0, 0.0, 350.0]),
            half,
            &filter,
        );
        let pb = NavQuery::new(&back).find_path(
            Vec3::from_recast([50.0, 0.0, 50.0]),
            Vec3::from_recast([350.0, 0.0, 350.0]),
            half,
            &filter,
        );
        assert_eq!(pa, pb);
        assert!(pa.as_ref().is_some_and(|p| !p.corridor.is_empty()));
    }

    #[test]
    fn navmesh_cache_rejects_truncated_and_bad_magic() {
        let mesh = build_grid_navmesh(1, 1, 2, 100.0, &[], &[]);
        let bytes = mesh.to_bytes().unwrap();
        assert!(NavMesh::from_bytes(&bytes[..bytes.len() / 2]).is_err());
        let mut bad = bytes.clone();
        bad[0] ^= 0xFF;
        assert!(NavMesh::from_bytes(&bad).is_err());
    }
}
