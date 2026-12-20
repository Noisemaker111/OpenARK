//! Offline, lossless client material prototype. The source map stays read-only.
//! Build a resident dictionary once, release its build index, then replay every
//! export against an independent read. Does not claim UE retains duplicate shaders.
use ark_package::{Package, summary::Summary};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};
use ue_archive::Reader;

fn word(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

// Only intern complete, bounded containers with a shader program chunk. Unknown
// forms stay literal. No equivalence inferred from the DXBC checksum or length.
fn container(b: &[u8]) -> Option<&[u8]> {
    if !b.starts_with(b"DXBC") || word(b, 20)? != 1 {
        return None;
    }
    let shader = b.get(..word(b, 24)?)?;
    let count = word(shader, 28)?;
    if !(1..=64).contains(&count) {
        return None;
    }
    let mut program = false;
    for i in 0..count {
        let pos = word(shader, 32 + 4 * i)?;
        if pos < 32 + 4 * count {
            return None;
        }
        let chunk = shader.get(pos..)?;
        let len = word(chunk, 4)?;
        chunk.get(..8 + len)?;
        program |= len >= 8 && matches!(chunk.get(..4)?, b"SHEX" | b"SHDR");
    }
    program.then_some(shader)
}

#[derive(Default)]
struct Material {
    // Each record consumes a run of literal bytes, then one shader reference.
    runs: Vec<[u32; 2]>,
    literal: Vec<u8>,
}

#[derive(Default)]
struct Pack {
    shaders: Vec<Arc<[u8]>>,
    materials: Vec<Material>,
}

impl Pack {
    fn add(&mut self, index: &mut HashMap<Arc<[u8]>, u32>, bytes: &[u8]) {
        let mut record = Material::default();
        let (mut pos, mut cursor) = (0, 0);
        while let Some(offset) = bytes[pos..].iter().position(|&b| b == b'D') {
            pos += offset;
            let Some(blob) = container(&bytes[pos..]) else {
                pos += 1;
                continue;
            };
            let id = if let Some(&id) = index.get(blob) {
                id
            } else {
                let id = self.shaders.len() as u32;
                let copy: Arc<[u8]> = blob.into();
                self.shaders.push(copy.clone());
                index.insert(copy, id);
                id
            };
            record.literal.extend_from_slice(&bytes[cursor..pos]);
            record.runs.push([(pos - cursor) as u32, id]);
            pos += blob.len();
            cursor = pos;
        }
        record.literal.extend_from_slice(&bytes[cursor..]);
        record.literal.shrink_to_fit();
        record.runs.shrink_to_fit();
        self.materials.push(record);
    }

    // A consumer can use the original immutable shader slices directly. A contiguous
    // UE archive reader would still pay a copy and needs a separate integration test.
    fn visit(&self, i: usize, mut consume: impl FnMut(&[u8]) -> Result<(), &'static str>) -> Result<(), &'static str> {
        let mat = self.materials.get(i).ok_or("missing material")?;
        let mut rest = &mat.literal[..];
        for &[len, id] in &mat.runs {
            let (head, tail) = rest.split_at_checked(len as usize).ok_or("invalid literal")?;
            consume(head)?;
            consume(self.shaders.get(id as usize).ok_or("missing shader")?)?;
            rest = tail;
        }
        consume(rest)
    }

    fn verify(&self, i: usize, mut expected: &[u8]) -> Result<(), &'static str> {
        self.visit(i, |span| {
            expected = expected.strip_prefix(span).ok_or("changed material content")?;
            Ok(())
        })?;
        if !expected.is_empty() {
            return Err("missing material suffix");
        }
        Ok(())
    }
}

struct Source {
    path: PathBuf,
    ranges: Vec<(u64, usize)>,
}

fn inspect(path: &Path) -> Result<Source, Box<dyn std::error::Error>> {
    let mut file = File::open(path)?;
    let mut header = vec![0; 4096.min(file.metadata()?.len() as usize)];
    file.read_exact(&mut header)?;
    let summary = Summary::read(&mut Reader::new(&header))?;
    let size = usize::try_from(summary.total_header_size)?;
    if size > 64 * 1024 * 1024 {
        return Err("oversize package header".into());
    }
    header.resize(size, 0);
    file.rewind()?;
    file.read_exact(&mut header)?;
    let package = Package::read(&header)?;
    let mut ranges = Vec::new();
    let length = file.metadata()?.len();
    for e in &package.exports {
        if e.class == i32::MIN {
            return Err("invalid class".into());
        }
        if !matches!(
            package.class_of(e).as_str(),
            "Material" | "MaterialInstanceConstant" | "LandscapeMaterialInstanceConstant"
        ) {
            continue;
        }
        let (start, len) = (u64::try_from(e.serial_offset)?, usize::try_from(e.serial_size)?);
        if start < size as u64 || start > length || len as u64 > length - start || len > 128 * 1024 * 1024 {
            return Err("invalid material range".into());
        }
        ranges.push((start, len));
    }
    ranges.sort_unstable();
    if ranges.is_empty() || ranges.windows(2).any(|p| p[0].0 + p[0].1 as u64 > p[1].0) {
        return Err("missing or overlapping material ranges".into());
    }
    Ok(Source {
        path: path.to_owned(),
        ranges,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args_os()
        .nth(1)
        .ok_or("expected a cooked ASE package path or - for a list on stdin")?;
    let paths = if arg == "-" {
        std::io::stdin()
            .lines()
            .map(|line| line.map(PathBuf::from))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![PathBuf::from(arg)]
    };
    if paths.is_empty() {
        return Err("empty package list".into());
    }
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    let mut pack = Pack::default();
    let mut buf = Vec::new();
    let mut index = HashMap::new();
    for path in paths {
        let path = path.canonicalize()?;
        if !seen.insert(path.clone()) {
            return Err("repeated package path".into());
        }
        let source = inspect(&path)?;
        let mut file = File::open(&path)?;
        for &(start, len) in &source.ranges {
            buf.resize(len, 0);
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut buf)?;
            pack.add(&mut index, &buf);
        }
        sources.push(source);
    }
    drop(index);
    drop(seen);
    let packages = sources.len();
    let mut original = 0u64;
    let mut verified = 0;
    for source in sources {
        let mut file = File::open(source.path)?;
        for (start, len) in source.ranges {
            file.seek(SeekFrom::Start(start))?;
            buf.resize(len, 0);
            file.read_exact(&mut buf)?;
            pack.verify(verified, &buf)
                .map_err(|why| format!("{why} at export {verified}"))?;
            verified += 1;
            original += len as u64;
        }
    }
    let unique = pack.shaders.iter().map(|b| b.len()).sum::<usize>();
    let literals = pack.materials.iter().map(|m| m.literal.len()).sum::<usize>();
    let refs = pack.materials.iter().map(|m| m.runs.len()).sum::<usize>();
    let allocated = unique
        + pack.shaders.len() * 2 * size_of::<usize>()
        + pack.shaders.capacity() * size_of::<Arc<[u8]>>()
        + pack.materials.capacity() * size_of::<Material>()
        + pack
            .materials
            .iter()
            .map(|m| m.runs.capacity() * 8 + m.literal.capacity())
            .sum::<usize>();
    println!(
        "verified_exports={verified} packages={packages} source_bytes={original} shader_instances={refs} shader_bytes={} distinct={} distinct_bytes={unique} literal_bytes={literals} reference_bytes={} resident_capacity_bytes={allocated} verification_buffer_bytes={} replay_copy_bytes=0",
        original - literals as u64,
        pack.shaders.len(),
        refs * 8,
        buf.capacity()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_replay_and_invalid_reference() {
        let mut shader = vec![0; 52];
        shader[..4].copy_from_slice(b"DXBC");
        shader[20] = 1;
        shader[24] = 52;
        shader[28] = 1;
        shader[32] = 36;
        shader[36..40].copy_from_slice(b"SHEX");
        shader[40] = 8;
        let mut second = shader.clone();
        second[51] = 1;
        let source = [b"DXBC".as_slice(), &shader, &second, b"raw", &shader, b"tail"].concat();
        let mut p = Pack::default();
        let mut index = HashMap::new();
        p.add(&mut index, &source);
        p.add(&mut index, &shader);
        assert_eq!(p.shaders.len(), 2);
        assert_eq!(p.materials[0].runs.len(), 3);
        p.verify(0, &source).unwrap();
        assert!(p.verify(0, &source[..source.len() - 1]).is_err());
        assert!(p.verify(1, &second).is_err());
        assert!(p.verify(1, &source).is_err());
        p.shaders.clear();
        assert!(p.verify(1, &shader).is_err());
        shader[32] = 255;
        assert_eq!(container(&shader), None);
    }
}
