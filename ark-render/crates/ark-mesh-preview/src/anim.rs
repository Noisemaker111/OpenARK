//! A cooked `UAnimSequence` and the pose it gives a mesh at a time.

use crate::content::Content;
use crate::math::{Transform, V3, add, mul, qnlerp, sub};
use crate::mesh::{Bone, read_skeleton};
use crate::package::{Package, Reader, Value};

struct Track {
    bone: String,
    positions: Vec<(f32, V3)>,
    rotations: Vec<(f32, [f32; 4])>,
}

pub struct Anim {
    pub length: f32,
    tracks: Vec<Track>,
}

/// Component-space bone transforms for a mesh, at `time` seconds (looping).
pub fn pose(bones: &[Bone], anim: Option<&Anim>, time: f32) -> Vec<Transform> {
    let mut out: Vec<Transform> = Vec::with_capacity(bones.len());
    for b in bones {
        let mut local = b.local;
        if let Some((a, t)) = anim.and_then(|a| Some((a, a.tracks.iter().find(|t| t.bone == b.name)?))) {
            let at = if a.length > 0.0 { (time / a.length).rem_euclid(1.0) } else { 0.0 };
            if let Some(r) = sample(&t.rotations, at, qnlerp) {
                local.rot = r;
            }
            // Root motion aside, ARK's creature skeletons animate translation as authored.
            if let Some(p) = sample(&t.positions, at, |x, y, f| add(x, mul(sub(y, x), f))) {
                local.pos = p;
            }
        }
        let world = match b.parent {
            Some(p) => Transform::compose(&out[p], &local),
            None => local,
        };
        out.push(world);
    }
    out
}

fn sample<T: Copy>(keys: &[(f32, T)], at: f32, lerp: impl Fn(T, T, f32) -> T) -> Option<T> {
    let next = keys.iter().position(|k| k.0 >= at);
    match next {
        Some(0) => keys.first().map(|k| k.1),
        Some(i) => {
            let ((t0, a), (t1, b)) = (keys[i - 1], keys[i]);
            Some(lerp(a, b, if t1 > t0 { (at - t0) / (t1 - t0) } else { 0.0 }))
        }
        None => keys.last().map(|k| k.1),
    }
}

impl Anim {
    pub fn read(content: &Content, game_path: &str) -> Result<Self, String> {
        let pkg = content.package(game_path)?;
        let export = pkg.export_of_class("AnimSequence").ok_or_else(|| format!("{game_path}: not an AnimSequence"))?;
        let (props, native) = pkg.properties(export)?;
        let frames = props.float("NumFrames").unwrap_or(1.0) as usize;
        let length = props.float("SequenceLength").unwrap_or(0.0);
        for (key, want) in [("RotationCompressionFormat", "ACF_Float96NoW"), ("KeyEncodingFormat", "AKF_VariableKeyLerp")] {
            let got = props.text(key).unwrap_or(want);
            if got != want {
                return Err(format!("{game_path}: {key} {got} is not decoded"));
            }
        }
        if props.text("TranslationCompressionFormat").is_some_and(|f| f != "ACF_None" && f != "ACF_Float96NoW") {
            return Err(format!("{game_path}: compressed translations are not decoded"));
        }
        let ints = |name: &str| -> Vec<i64> { props.array(name).iter().map(|v| if let Value::Int(i) = v { *i } else { -1 }).collect() };
        let offsets = ints("CompressedTrackOffsets");
        let table: Vec<usize> = props
            .array("TrackToSkeletonMapTable")
            .iter()
            .map(|v| match v {
                Value::Struct(s) => s.float("BoneTreeIndex").unwrap_or(0.0) as usize,
                _ => 0,
            })
            .collect();
        if offsets.len() != table.len() * 4 {
            return Err(format!("{game_path}: {} offsets for {} tracks", offsets.len(), table.len()));
        }
        let skeleton = props.obj("Skeleton").and_then(|s| content.target(s)).ok_or_else(|| format!("{game_path}: no skeleton"))?;
        let names = skeleton_names(&*content.package(skeleton)?)?;

        let mut r = Reader::new(&pkg.data[..export.offset + export.size], native);
        r.skip(4 + 16 + 2)?; // object GUID flag, skeleton GUID, strip flags
        let n = r.count(1)?;
        let stream = r.bytes(n)?;

        let mut tracks = Vec::with_capacity(table.len());
        for (i, &bone) in table.iter().enumerate() {
            let o = &offsets[i * 4..i * 4 + 4];
            let positions = keys(stream, o[0], o[1], frames, |r| r.vec3())?;
            let rotations = keys(stream, o[2], o[3], frames, |r| {
                let [x, y, z] = r.vec3()?;
                Ok([x, y, z, (1.0 - x * x - y * y - z * z).max(0.0).sqrt()])
            })?;
            let bone = names.get(bone).cloned().ok_or_else(|| format!("{game_path}: track bone {bone} not in the skeleton"))?;
            tracks.push(Track { bone, positions, rotations });
        }
        Ok(Self { length, tracks })
    }
}

fn skeleton_names(pkg: &Package) -> Result<Vec<String>, String> {
    let export = pkg.export_of_class("Skeleton").ok_or("no Skeleton in package")?;
    let (_, native) = pkg.properties(export)?;
    let mut r = Reader::new(&pkg.data[..export.offset + export.size], native);
    r.skip(4)?;
    Ok(read_skeleton(pkg, &mut r)?.into_iter().map(|b| b.name).collect())
}

/// `count` values at `offset`, then (for more than one) the frame number of each, 4-byte aligned.
fn keys<T>(
    stream: &[u8],
    offset: i64,
    count: i64,
    frames: usize,
    read: impl Fn(&mut Reader<'_>) -> Result<T, String>,
) -> Result<Vec<(f32, T)>, String> {
    let (Ok(offset), Ok(count)) = (usize::try_from(offset), usize::try_from(count)) else { return Ok(Vec::new()) };
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut r = Reader::new(stream, offset);
    let values = (0..count).map(|_| read(&mut r)).collect::<Result<Vec<_>, _>>()?;
    if count == 1 {
        return Ok(values.into_iter().map(|v| (0.0, v)).collect());
    }
    r.pos = r.pos.next_multiple_of(4);
    let last = frames.saturating_sub(1).max(1) as f32;
    values.into_iter().map(|v| Ok((f32::from(if frames > 255 { r.u16()? } else { u16::from(r.u8()?) }) / last, v))).collect()
}
