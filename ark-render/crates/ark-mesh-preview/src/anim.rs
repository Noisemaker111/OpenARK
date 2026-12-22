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

/// Local-space bone transforms for a mesh at `time` seconds (looping).
pub fn pose_local(bones: &[Bone], anim: Option<&Anim>, time: f32) -> Vec<Transform> {
    let mut out = Vec::with_capacity(bones.len());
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
        out.push(local);
    }
    out
}

/// Forward kinematics from local-space bone transforms into component space.
pub fn fk(bones: &[Bone], locals: &[Transform]) -> Vec<Transform> {
    let mut out: Vec<Transform> = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let local = locals.get(i).copied().unwrap_or(b.local);
        let world = match b.parent {
            Some(p) => Transform::compose(&out[p], &local),
            None => local,
        };
        out.push(world);
    }
    out
}

/// Component-space bone transforms for a mesh, at `time` seconds (looping).
pub fn pose(bones: &[Bone], anim: Option<&Anim>, time: f32) -> Vec<Transform> {
    fk(bones, &pose_local(bones, anim, time))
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
        let text = |name: &str| props.text(name).unwrap_or("").to_owned();
        let per_track = text("KeyEncodingFormat") == "AKF_PerTrackCompression";
        let timed = text("KeyEncodingFormat") != "AKF_ConstantKeyLerp";
        let rotation_format = match text("RotationCompressionFormat").as_str() {
            "" | "ACF_Float96NoW" | "ACF_None" => FLOAT96,
            "ACF_Fixed48NoW" => FIXED48,
            "ACF_IntervalFixed32NoW" => INTERVAL32,
            "ACF_Fixed32NoW" => FIXED32,
            _ if per_track => FLOAT96,
            f => return Err(format!("{game_path}: rotation format {f} is not decoded")),
        };
        if !per_track && !matches!(text("TranslationCompressionFormat").as_str(), "" | "ACF_None" | "ACF_Float96NoW") {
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
        let per_bone = if per_track { 2 } else { 4 };
        if offsets.len() != table.len() * per_bone {
            return Err(format!("{game_path}: {} offsets for {} tracks", offsets.len(), table.len()));
        }
        let skeleton = props.obj("Skeleton").and_then(|s| content.target(s)).ok_or_else(|| format!("{game_path}: no skeleton"))?;
        let names = skeleton_names(&*content.package(skeleton)?)?;

        let mut r = Reader::new(&pkg.data[..export.offset + export.size], native);
        r.skip(4 + 16 + 2)?; // object GUID flag, skeleton GUID, strip flags
        let n = r.count(1)?;
        let mut stream = std::borrow::Cow::Borrowed(r.bytes(n)?);
        if per_track && let Some(Value::Struct(scale)) = props.get("CompressedScaleOffsets") {
            let step = scale.float("StripSize").unwrap_or(1.0).max(1.0) as usize;
            let scales: Vec<i64> = scale.array("OffsetData").iter().map(|v| if let Value::Int(i) = v { *i } else { -1 }).collect();
            if !scales.is_empty() {
                let scale_of = |track: usize| scales.get(track * step).copied().unwrap_or(-1);
                stream = std::borrow::Cow::Owned(spread(&stream, &offsets, scale_of, frames)?);
            }
        }
        let stream: &[u8] = &stream;

        let mut tracks = Vec::with_capacity(table.len());
        for (i, &bone) in table.iter().enumerate() {
            let o = &offsets[i * per_bone..(i + 1) * per_bone];
            let (positions, rotations) = if per_track {
                (packed_track(stream, o[0], frames, vector_key)?, packed_track(stream, o[1], frames, quat_key)?)
            } else {
                let positions = keys(stream, o[0], o[1], frames, timed, false, |r, _| r.vec3())?;
                // A lone key is always stored as three floats.
                let format = if o[3] == 1 { FLOAT96 } else { rotation_format };
                let ranged = format == INTERVAL32;
                (positions, keys(stream, o[2], o[3], frames, timed, ranged, |r, range| quat_key(r, format, 7, range))?)
            };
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

const FLOAT96: u32 = 1;
const FIXED48: u32 = 2;
const INTERVAL32: u32 = 3;
const FIXED32: u32 = 4;
const IDENTITY: u32 = 6;

/// Minimum and range per axis for `IntervalFixed32` keys.
type Range = [[f32; 2]; 3];

fn read_range(r: &mut Reader<'_>, mask: u32) -> Result<Range, String> {
    let mut range = [[0.0; 2]; 3];
    for (axis, slot) in range.iter_mut().enumerate() {
        if mask & (1 << axis) != 0 {
            *slot = [r.f32()?, r.f32()?];
        }
    }
    Ok(range)
}

fn with_w([x, y, z]: V3) -> [f32; 4] {
    [x, y, z, (1.0 - x * x - y * y - z * z).max(0.0).sqrt()]
}

fn quat_key(r: &mut Reader<'_>, format: u32, mask: u32, range: &Range) -> Result<[f32; 4], String> {
    Ok(with_w(match format {
        0 | FLOAT96 => r.vec3()?,
        FIXED48 => {
            let mut v = [0.0; 3];
            for (axis, out) in v.iter_mut().enumerate() {
                if mask & (1 << axis) != 0 {
                    *out = (f32::from(r.u16()?) - 32767.0) / 32767.0;
                }
            }
            v
        }
        INTERVAL32 | FIXED32 => {
            // Bit fields from the low end: Z 10, Y 11, X 11.
            let p = r.u32()?;
            let v = [(p >> 21) as f32 / 1023.0 - 1.0, ((p >> 10) & 0x7ff) as f32 / 1023.0 - 1.0, (p & 0x3ff) as f32 / 511.0 - 1.0];
            if format == FIXED32 { v } else { std::array::from_fn(|i| v[i] * range[i][1] + range[i][0]) }
        }
        IDENTITY => [0.0; 3],
        f => return Err(format!("rotation key format {f} is not decoded")),
    }))
}

fn vector_key(r: &mut Reader<'_>, format: u32, mask: u32, range: &Range) -> Result<V3, String> {
    let mut v = [0.0; 3];
    match format {
        // No axis bits means all three floats are stored.
        0 | FLOAT96 if mask & 7 == 0 => return r.vec3(),
        0 | FLOAT96 | FIXED48 => {
            for (axis, out) in v.iter_mut().enumerate() {
                if mask & (1 << axis) != 0 {
                    *out = if format == FIXED48 { f32::from(r.u16()?) - 255.0 } else { r.f32()? };
                }
            }
        }
        INTERVAL32 => {
            // Bit fields from the low end: X 10, Y 11, Z 11.
            let p = r.u32()?;
            let raw = [(p & 0x3ff) as f32 / 511.0 - 1.0, ((p >> 10) & 0x7ff) as f32 / 1023.0 - 1.0, (p >> 21) as f32 / 1023.0 - 1.0];
            v = std::array::from_fn(|i| raw[i] * range[i][1] + range[i][0]);
        }
        IDENTITY => {}
        f => return Err(format!("translation key format {f} is not decoded")),
    }
    Ok(v)
}

fn frame_times<T>(r: &mut Reader<'_>, values: Vec<T>, frames: usize, timed: bool) -> Result<Vec<(f32, T)>, String> {
    let count = values.len();
    if !timed || count <= 1 {
        let last = count.saturating_sub(1).max(1) as f32;
        return Ok(values.into_iter().enumerate().map(|(i, v)| (i as f32 / last, v)).collect());
    }
    r.pos = r.pos.next_multiple_of(4);
    let last = frames.saturating_sub(1).max(1) as f32;
    values.into_iter().map(|v| Ok((f32::from(if frames > 255 { r.u16()? } else { u16::from(r.u8()?) }) / last, v))).collect()
}

/// Cooked streams with scale tracks are packed back to back (translation, rotation, scale per
/// track); the engine copies each to its stated offset on load, and the padding between parts
/// follows the destination's alignment.
fn spread(src: &[u8], offsets: &[i64], scale_of: impl Fn(usize) -> i64, frames: usize) -> Result<Vec<u8>, String> {
    let mut dst = vec![0u8; src.len()];
    let mut from = 0usize;
    for (track, pair) in offsets.chunks_exact(2).enumerate() {
        for offset in [pair[0], pair[1], scale_of(track)] {
            let Ok(mut to) = usize::try_from(offset) else { continue };
            let mut copy = |dst: &mut [u8], n: usize, to: &mut usize| -> Result<(), String> {
                let part = src.get(from..from + n).ok_or("animation stream ends inside a track")?;
                dst.get_mut(*to..*to + n).ok_or("track offset past the animation stream")?.copy_from_slice(part);
                from += n;
                *to += n;
                Ok(())
            };
            let at = to;
            copy(&mut dst, 4, &mut to)?;
            let header = u32::from_le_bytes(dst[at..at + 4].try_into().map_err(|_| "track header")?);
            let (format, mask, count) = (header >> 28, (header >> 24) & 0xf, (header & 0x00ff_ffff) as usize);
            // Stored components per axis mask; no bits means all three.
            let parts = [3, 1, 1, 2, 1, 2, 2, 3][(mask & 7) as usize];
            if format == INTERVAL32 {
                copy(&mut dst, parts * 8, &mut to)?;
            }
            let keys = match format {
                0 | FLOAT96 => 4 * parts * count,
                FIXED48 => 2 * parts * count,
                INTERVAL32 | FIXED32 | 5 => 4 * count,
                _ => 0,
            };
            copy(&mut dst, keys, &mut to)?;
            if mask & 8 != 0 {
                let pad = to.next_multiple_of(4) - to;
                copy(&mut dst, pad, &mut to)?;
                copy(&mut dst, count * if frames > 255 { 2 } else { 1 }, &mut to)?;
            }
            let pad = to.next_multiple_of(4).min(src.len()) - to;
            copy(&mut dst, pad, &mut to)?;
        }
    }
    Ok(dst)
}

/// A per-track compressed track: a header word (format, axis mask, key count), then its keys.
/// Offset -1 leaves the bone in its bind pose.
fn packed_track<T>(
    stream: &[u8],
    offset: i64,
    frames: usize,
    read: impl Fn(&mut Reader<'_>, u32, u32, &Range) -> Result<T, String>,
) -> Result<Vec<(f32, T)>, String> {
    let Ok(offset) = usize::try_from(offset) else { return Ok(Vec::new()) };
    let mut r = Reader::new(stream, offset);
    let info = r.u32()?;
    let (format, mask, count) = (info >> 28, (info >> 24) & 0xf, (info & 0x00ff_ffff) as usize);
    if count > stream.len() {
        return Err(format!("track with {count} keys"));
    }
    let range = read_range(&mut r, if format == INTERVAL32 { mask } else { 0 })?;
    let values = (0..count).map(|_| read(&mut r, format, mask, &range)).collect::<Result<Vec<_>, _>>()?;
    frame_times(&mut r, values, frames, mask & 8 != 0)
}

/// `count` values at `offset`, then (for more than one) the frame number of each, 4-byte aligned.
fn keys<T>(
    stream: &[u8],
    offset: i64,
    count: i64,
    frames: usize,
    timed: bool,
    ranged: bool,
    read: impl Fn(&mut Reader<'_>, &Range) -> Result<T, String>,
) -> Result<Vec<(f32, T)>, String> {
    let (Ok(offset), Ok(count)) = (usize::try_from(offset), usize::try_from(count)) else { return Ok(Vec::new()) };
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > stream.len() {
        return Err(format!("track with {count} keys"));
    }
    let mut r = Reader::new(stream, offset);
    let range = read_range(&mut r, if ranged { 7 } else { 0 })?;
    let values = (0..count).map(|_| read(&mut r, &range)).collect::<Result<Vec<_>, _>>()?;
    frame_times(&mut r, values, frames, timed)
}
