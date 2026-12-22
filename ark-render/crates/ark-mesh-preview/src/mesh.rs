//! A cooked `USkeletalMesh` (UE4.5): reference skeleton and the highest level of detail.

use crate::math::{Quat, Transform, V3};
use crate::package::{ObjRef, Package, Reader};

pub struct Bone {
    pub name: String,
    /// `None` for the root.
    pub parent: Option<usize>,
    pub local: Transform,
}

pub struct Vertex {
    pub pos: V3,
    pub normal: V3,
    pub tangent: V3,
    /// Handedness of the bitangent.
    pub sign: f32,
    pub uv: [f32; 2],
    /// `(skeleton bone, weight 0..1)`, unused slots weigh 0.
    pub bones: [(u16, f32); 8],
}

pub struct Section {
    pub material: usize,
    pub indices: std::ops::Range<usize>,
}

pub struct Mesh {
    pub materials: Vec<Option<ObjRef>>,
    pub bones: Vec<Bone>,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub sections: Vec<Section>,
    pub skeleton: Option<ObjRef>,
}

pub fn read_transform(r: &mut Reader<'_>) -> Result<Transform, String> {
    let rot: Quat = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
    let pos = r.vec3()?;
    let scale = r.vec3()?;
    Ok(Transform { rot, pos, scale })
}

/// `FReferenceSkeleton`: bone names and parents, the bind pose, and a name lookup.
pub fn read_skeleton(pkg: &Package, r: &mut Reader<'_>) -> Result<Vec<Bone>, String> {
    let n = r.count(12)?;
    let mut bones = Vec::with_capacity(n);
    for i in 0..n {
        let name = pkg.fname(r)?;
        let parent = r.i32()?;
        let parent = usize::try_from(parent).ok().filter(|&p| p < i);
        bones.push(Bone { name, parent, local: Transform::IDENTITY });
    }
    if r.count(40)? != n {
        return Err("bind pose does not match the bone list".into());
    }
    for b in &mut bones {
        b.local = read_transform(r)?;
    }
    let map = r.count(12)?;
    r.skip(map * 12)?;
    Ok(bones)
}

struct Chunk {
    base: usize,
    end: usize,
    bone_map: Vec<u16>,
}

fn unpack(b: &[u8]) -> (V3, f32) {
    let f = |v: u8| f32::from(v) / 127.5 - 1.0;
    ([f(b[0]), f(b[1]), f(b[2])], f(b[3]))
}

fn half(b: &[u8]) -> f32 {
    let h = u16::from_le_bytes([b[0], b[1]]);
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exp, man) = (i32::from((h >> 10) & 0x1f), f32::from(h & 0x3ff));
    sign * match exp {
        0 => man * 2f32.powi(-24),
        31 => 0.0,
        _ => (1.0 + man / 1024.0) * 2f32.powi(exp - 15),
    }
}

impl Mesh {
    pub fn read(pkg: &Package) -> Result<Self, String> {
        let export = pkg.export_of_class("SkeletalMesh").ok_or("no SkeletalMesh in package")?;
        let (props, native) = pkg.properties(export)?;
        let mut r = Reader::new(&pkg.data[..export.offset + export.size], native);
        r.skip(4)?; // object GUID flag
        r.skip(2)?; // strip flags
        r.skip(28)?; // bounds
        let materials = (0..r.count(8)?)
            .map(|_| {
                let m = pkg.resolve(r.i32()?);
                r.skip(4)?; // casts shadow
                Ok(m)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let bones = read_skeleton(pkg, &mut r)?;
        if r.count(4)? == 0 {
            return Err("mesh has no levels of detail".into());
        }

        // LOD 0.
        r.skip(2)?;
        let mut sections = Vec::new();
        for _ in 0..r.count(12)? {
            r.skip(2)?;
            let material = usize::from(r.u16()?);
            r.skip(2)?; // chunk
            let base = r.i32()? as usize;
            let tris = r.i32()? as usize;
            r.skip(1 + 4 + 2 + 1)?; // sorting, disabled, cloth section, cloth LOD
            sections.push(Section { material, indices: base..base + tris * 3 });
        }
        r.skip(1)?; // index width, repeated below
        let width = r.i32()?;
        let n = r.count(width as usize)?;
        let indices: Vec<u32> = match width {
            2 => r.bytes(n * 2)?.chunks_exact(2).map(|c| u32::from(u16::from_le_bytes([c[0], c[1]]))).collect(),
            4 => r.bytes(n * 4)?.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect(),
            w => return Err(format!("index width {w}")),
        };
        let active = r.count(2)?;
        r.skip(active * 2)?;
        let mut chunks = Vec::new();
        for _ in 0..r.count(12)? {
            r.skip(2)?;
            let base = r.i32()? as usize;
            let bone_map = (0..r.count(2)?).map(|_| r.u16()).collect::<Result<Vec<_>, _>>()?;
            let (rigid, soft) = (r.i32()? as usize, r.i32()? as usize);
            r.skip(4)?; // max influences
            let cloth = r.count(56)?;
            r.skip(cloth * 56)?;
            for _ in 0..2 {
                let n = r.count(12)?;
                r.skip(n * 12)?;
            }
            r.skip(4)?; // cloth asset
            chunks.push(Chunk { base, end: base + rigid + soft, bone_map });
        }
        r.skip(8)?; // size, vertex count
        let required = r.count(2)?;
        r.skip(required * 2)?;
        let import_map = r.count(4)?;
        r.skip(import_map * 4 + 4)?;
        let uv_sets = r.i32()? as usize;

        r.skip(2)?;
        r.skip(4)?; // texture coordinate count
        let full_uv = r.i32()? != 0;
        let influences = if r.i32()? != 0 { 8 } else { 4 };
        r.skip(24)?; // extension, origin
        let stride = r.i32()? as usize;
        let count = r.count(stride)?;
        let expected = 8 + influences * 2 + 12 + uv_sets * if full_uv { 8 } else { 4 };
        if stride != expected {
            return Err(format!("vertex stride {stride}, expected {expected}"));
        }
        let raw = r.bytes(stride * count)?;
        let mut vertices = Vec::with_capacity(count);
        for (i, v) in raw.chunks_exact(stride).enumerate() {
            let chunk = chunks.iter().find(|c| i >= c.base && i < c.end).ok_or("vertex outside every chunk")?;
            let (tangent, _) = unpack(&v[0..4]);
            let (normal, sign) = unpack(&v[4..8]);
            let mut b = [(0u16, 0.0f32); 8];
            for k in 0..influences {
                let w = f32::from(v[8 + influences + k]) / 255.0;
                if w > 0.0 {
                    let bone = *chunk.bone_map.get(usize::from(v[8 + k])).ok_or("bone outside the chunk's map")?;
                    b[k] = (bone, w);
                }
            }
            let at = 8 + influences * 2;
            let f = |o: usize| f32::from_le_bytes([v[o], v[o + 1], v[o + 2], v[o + 3]]);
            let pos = [f(at), f(at + 4), f(at + 8)];
            let uv = if full_uv { [f(at + 12), f(at + 16)] } else { [half(&v[at + 12..]), half(&v[at + 14..])] };
            vertices.push(Vertex { pos, normal, tangent, sign, uv, bones: b });
        }
        if indices.iter().any(|&i| i as usize >= vertices.len()) {
            return Err("triangle index past the vertex buffer".into());
        }
        if sections.iter().any(|s| s.indices.end > indices.len()) {
            return Err("section past the index buffer".into());
        }
        Ok(Self { materials, bones, vertices, indices, sections, skeleton: props.obj("Skeleton").cloned() })
    }
}
