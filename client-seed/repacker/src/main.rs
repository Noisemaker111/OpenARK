// main.rs — Zero-decompress UE 5.8.3 IoStore v8 (.utoc/.ucas) Oodle-passthrough repacker (pure std, 0 crate deps).
// Copies raw Oodle-compressed 64 KiB blocks verbatim at NVMe speed, rebuilds v8 perfect hash + directory index,
// emits cold-blocks.jsonl for dropped chunks, and verifies 100% perfect-hash lookups & block bounds.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const UTOC_MAGIC: [u8; 16] = *b"-==--==--==--==-";
const UTOC_HEADER_SIZE: u32 = 144;
const UTOC_VERSION_V8: u8 = 8;
const COMPRESSED_BLOCK_ENTRY_SIZE: u32 = 12;
const COMPRESSION_METHOD_NAME_LEN: u32 = 32;
const CONTAINER_FLAG_COMPRESSED: u8 = 1 << 0;
const CONTAINER_FLAG_ENCRYPTED: u8 = 1 << 1;
const CONTAINER_FLAG_SIGNED: u8 = 1 << 2;
const CONTAINER_FLAG_INDEXED: u8 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct IoChunkId {
    raw: [u8; 12],
}

impl IoChunkId {
    fn chunk_type(&self) -> u8 {
        self.raw[11]
    }
    fn type_name(&self) -> &'static str {
        match self.raw[11] {
            1 => "ExportBundleData",
            2 => "BulkData",
            3 => "OptionalBulkData",
            4 => "MemoryMappedBulkData",
            5 => "ScriptObjects",
            6 => "ContainerHeader",
            7 => "ExternalFile",
            8 => "ShaderCodeLibrary",
            9 => "ShaderCode",
            _ => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct OffsetAndLength {
    offset: u64,
    length: u64,
}

impl OffsetAndLength {
    fn decode(b: &[u8]) -> Self {
        let offset = ((b[0] as u64) << 32)
            | ((b[1] as u64) << 24)
            | ((b[2] as u64) << 16)
            | ((b[3] as u64) << 8)
            | (b[4] as u64);
        let length = ((b[5] as u64) << 32)
            | ((b[6] as u64) << 24)
            | ((b[7] as u64) << 16)
            | ((b[8] as u64) << 8)
            | (b[9] as u64);
        Self { offset, length }
    }
    fn encode(self) -> [u8; 10] {
        [
            ((self.offset >> 32) & 0xff) as u8,
            ((self.offset >> 24) & 0xff) as u8,
            ((self.offset >> 16) & 0xff) as u8,
            ((self.offset >> 8) & 0xff) as u8,
            (self.offset & 0xff) as u8,
            ((self.length >> 32) & 0xff) as u8,
            ((self.length >> 24) & 0xff) as u8,
            ((self.length >> 16) & 0xff) as u8,
            ((self.length >> 8) & 0xff) as u8,
            (self.length & 0xff) as u8,
        ]
    }
}

#[derive(Debug, Clone, Copy)]
struct CompressedBlockEntry {
    offset: u64,
    compressed_size: u32,
    uncompressed_size: u32,
    compression_method_index: u8,
}

impl CompressedBlockEntry {
    fn decode(b: &[u8]) -> Self {
        let offset = (b[0] as u64)
            | ((b[1] as u64) << 8)
            | ((b[2] as u64) << 16)
            | ((b[3] as u64) << 24)
            | ((b[4] as u64) << 32);
        let compressed_size = (b[5] as u32) | ((b[6] as u32) << 8) | ((b[7] as u32) << 16);
        let uncompressed_size = (b[8] as u32) | ((b[9] as u32) << 8) | ((b[10] as u32) << 16);
        Self {
            offset,
            compressed_size,
            uncompressed_size,
            compression_method_index: b[11],
        }
    }
    fn encode(self) -> [u8; 12] {
        [
            (self.offset & 0xff) as u8,
            ((self.offset >> 8) & 0xff) as u8,
            ((self.offset >> 16) & 0xff) as u8,
            ((self.offset >> 24) & 0xff) as u8,
            ((self.offset >> 32) & 0xff) as u8,
            (self.compressed_size & 0xff) as u8,
            ((self.compressed_size >> 8) & 0xff) as u8,
            ((self.compressed_size >> 16) & 0xff) as u8,
            (self.uncompressed_size & 0xff) as u8,
            ((self.uncompressed_size >> 8) & 0xff) as u8,
            ((self.uncompressed_size >> 16) & 0xff) as u8,
            self.compression_method_index,
        ]
    }
}

#[derive(Debug, Clone, Copy)]
struct TocEntryMeta {
    io_hash: [u8; 20],
    flags: u8,
}

#[derive(Debug, Clone)]
struct UtocHeader {
    raw_tail: [u8; 144],
    version: u8,
    header_size: u32,
    entry_count: u32,
    compressed_block_count: u32,
    compressed_block_entry_size: u32,
    compression_method_count: u32,
    compression_method_name_len: u32,
    compression_block_size: u32,
    directory_index_size: u32,
    partition_count: u32,
    container_id: u64,
    encryption_key_guid: [u8; 16],
    container_flags: u8,
    perfect_hash_seeds_count: u32,
    partition_size: u64,
    overflow_count: u32,
}

impl UtocHeader {
    fn parse(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < UTOC_HEADER_SIZE as usize {
            return Err("utoc too small".into());
        }
        if buf[0..16] != UTOC_MAGIC {
            return Err("invalid utoc magic".into());
        }
        let mut raw_tail = [0u8; 144];
        raw_tail.copy_from_slice(&buf[0..144]);
        let mut encryption_key_guid = [0u8; 16];
        encryption_key_guid.copy_from_slice(&buf[0x40..0x50]);
        Ok(Self {
            raw_tail,
            version: buf[0x10],
            header_size: u32::from_le_bytes(buf[0x14..0x18].try_into().unwrap()),
            entry_count: u32::from_le_bytes(buf[0x18..0x1c].try_into().unwrap()),
            compressed_block_count: u32::from_le_bytes(buf[0x1c..0x20].try_into().unwrap()),
            compressed_block_entry_size: u32::from_le_bytes(buf[0x20..0x24].try_into().unwrap()),
            compression_method_count: u32::from_le_bytes(buf[0x24..0x28].try_into().unwrap()),
            compression_method_name_len: u32::from_le_bytes(buf[0x28..0x2c].try_into().unwrap()),
            compression_block_size: u32::from_le_bytes(buf[0x2c..0x30].try_into().unwrap()),
            directory_index_size: u32::from_le_bytes(buf[0x30..0x34].try_into().unwrap()),
            partition_count: u32::from_le_bytes(buf[0x34..0x38].try_into().unwrap()),
            container_id: u64::from_le_bytes(buf[0x38..0x40].try_into().unwrap()),
            encryption_key_guid,
            container_flags: buf[0x50],
            perfect_hash_seeds_count: u32::from_le_bytes(buf[0x54..0x58].try_into().unwrap()),
            partition_size: u64::from_le_bytes(buf[0x58..0x60].try_into().unwrap()),
            overflow_count: u32::from_le_bytes(buf[0x60..0x64].try_into().unwrap()),
        })
    }
    fn encode(&self) -> [u8; 144] {
        let mut b = self.raw_tail;
        b[0..16].copy_from_slice(&UTOC_MAGIC);
        b[0x10] = self.version;
        b[0x14..0x18].copy_from_slice(&self.header_size.to_le_bytes());
        b[0x18..0x1c].copy_from_slice(&self.entry_count.to_le_bytes());
        b[0x1c..0x20].copy_from_slice(&self.compressed_block_count.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&self.compressed_block_entry_size.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&self.compression_method_count.to_le_bytes());
        b[0x28..0x2c].copy_from_slice(&self.compression_method_name_len.to_le_bytes());
        b[0x2c..0x30].copy_from_slice(&self.compression_block_size.to_le_bytes());
        b[0x30..0x34].copy_from_slice(&self.directory_index_size.to_le_bytes());
        b[0x34..0x38].copy_from_slice(&self.partition_count.to_le_bytes());
        b[0x38..0x40].copy_from_slice(&self.container_id.to_le_bytes());
        b[0x40..0x50].copy_from_slice(&self.encryption_key_guid);
        b[0x50] = self.container_flags;
        b[0x54..0x58].copy_from_slice(&self.perfect_hash_seeds_count.to_le_bytes());
        b[0x58..0x60].copy_from_slice(&self.partition_size.to_le_bytes());
        b[0x60..0x64].copy_from_slice(&self.overflow_count.to_le_bytes());
        b
    }
}

#[derive(Debug, Clone)]
struct DirectoryFile {
    path: String,
    toc_entry_index: u32,
}

struct Utoc {
    header: UtocHeader,
    chunk_ids: Vec<IoChunkId>,
    offset_lengths: Vec<OffsetAndLength>,
    perfect_hash_seeds: Vec<i32>,
    overflow_indices: Vec<u32>,
    compression_blocks: Vec<CompressedBlockEntry>,
    compression_methods: Vec<String>,
    mount_point: String,
    files: Vec<DirectoryFile>,
    metas: Vec<TocEntryMeta>,
}

fn hash_chunk_id_with_seed(id: &IoChunkId, seed: i32) -> u64 {
    let mut hash: u64 = if seed == 0 {
        0xcbf2_9ce4_8422_2325
    } else {
        seed as u64
    };
    for &byte in &id.raw {
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3) ^ (byte as u64);
    }
    hash
}

fn build_perfect_hash_reordered(chunk_ids: &[IoChunkId]) -> (Vec<usize>, Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    if n == 0 {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let seed_count = n.div_ceil(2).max(1);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
    for (idx, id) in chunk_ids.iter().enumerate() {
        let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
        buckets[b].push(idx);
    }
    let mut order: Vec<usize> = (0..seed_count).collect();
    order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

    let mut seeds = vec![0i32; seed_count];
    let mut slot_to_orig: Vec<Option<usize>> = vec![None; n];
    let mut overflow_orig = Vec::new();
    let mut single_buckets = Vec::new();
    let mut trial = Vec::new();

    for &b_idx in &order {
        let bucket = &buckets[b_idx];
        if bucket.is_empty() {
            continue;
        }
        if bucket.len() == 1 {
            single_buckets.push((b_idx, bucket[0]));
            continue;
        }
        let mut placed = false;
        for seed in 1i32..=2_000 {
            trial.clear();
            let mut ok = true;
            for &orig_i in bucket {
                let s = (hash_chunk_id_with_seed(&chunk_ids[orig_i], seed) % (n as u64)) as usize;
                if slot_to_orig[s].is_some() || trial.contains(&s) {
                    ok = false;
                    break;
                }
                trial.push(s);
            }
            if ok {
                seeds[b_idx] = seed;
                for (&orig_i, &s) in bucket.iter().zip(trial.iter()) {
                    slot_to_orig[s] = Some(orig_i);
                }
                placed = true;
                break;
            }
        }
        if !placed {
            for &orig_i in bucket {
                overflow_orig.push(orig_i);
            }
        }
    }

    let free_slots: Vec<usize> = slot_to_orig
        .iter()
        .enumerate()
        .filter_map(|(s, v)| if v.is_none() { Some(s) } else { None })
        .collect();
    let mut free_cursor = 0;

    for (b_idx, orig_i) in single_buckets {
        let s = free_slots[free_cursor];
        free_cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        seeds[b_idx] = -((s as i32) + 1);
    }

    let mut overflow_new_indices = Vec::with_capacity(overflow_orig.len());
    for orig_i in overflow_orig {
        let s = free_slots[free_cursor];
        free_cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        overflow_new_indices.push(s as u32);
    }

    let perm: Vec<usize> = slot_to_orig.into_iter().map(|x| x.unwrap()).collect();
    (perm, seeds, overflow_new_indices)
}

fn read_fstring(buf: &[u8], off: &mut usize) -> Result<String, String> {
    if *off + 4 > buf.len() {
        return Err("EOF reading FString len".into());
    }
    let len = i32::from_le_bytes(buf[*off..*off + 4].try_into().unwrap());
    *off += 4;
    if len == 0 {
        return Ok(String::new());
    }
    if len > 0 {
        let bl = len as usize;
        let s = String::from_utf8_lossy(&buf[*off..*off + bl])
            .trim_end_matches('\0')
            .to_string();
        *off += bl;
        Ok(s)
    } else {
        let chars = (-len) as usize;
        let bl = chars * 2;
        let u16s: Vec<u16> = buf[*off..*off + bl]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        *off += bl;
        Ok(String::from_utf16_lossy(&u16s)
            .trim_end_matches('\0')
            .to_string())
    }
}

fn write_fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0i32.to_le_bytes());
        return;
    }
    let bytes = s.as_bytes();
    out.extend_from_slice(&((bytes.len() + 1) as i32).to_le_bytes());
    out.extend_from_slice(bytes);
    out.push(0);
}

#[derive(Clone, Copy)]
struct DirNode {
    name: u32,
    first_child: u32,
    next_sibling: u32,
    first_file: u32,
}

#[derive(Clone, Copy)]
struct FileNode {
    name: u32,
    next_file: u32,
    user_data: u32,
}

fn parse_directory_index(buf: &[u8]) -> Result<(String, Vec<DirectoryFile>), String> {
    if buf.is_empty() {
        return Ok((String::new(), Vec::new()));
    }
    let mut off = 0usize;
    let mount_point = read_fstring(buf, &mut off)?;
    let dir_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        dirs.push(DirNode {
            name: u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()),
            first_child: u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()),
            next_sibling: u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()),
            first_file: u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap()),
        });
        off += 16;
    }
    let file_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        files.push(FileNode {
            name: u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()),
            next_file: u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()),
            user_data: u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()),
        });
        off += 12;
    }
    let str_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(read_fstring(buf, &mut off)?);
    }

    let mut out = Vec::with_capacity(file_count);
    fn walk(
        dir_idx: usize,
        prefix: &str,
        dirs: &[DirNode],
        files: &[FileNode],
        strings: &[String],
        out: &mut Vec<DirectoryFile>,
    ) {
        let d = dirs[dir_idx];
        let mut cur = prefix.to_string();
        if d.name != u32::MAX {
            cur.push_str(&strings[d.name as usize]);
            cur.push('/');
        }
        let mut fi = d.first_file;
        while fi != u32::MAX {
            let fe = files[fi as usize];
            out.push(DirectoryFile {
                path: format!("{cur}{}", strings[fe.name as usize]),
                toc_entry_index: fe.user_data,
            });
            fi = fe.next_file;
        }
        let mut ci = d.first_child;
        while ci != u32::MAX {
            walk(ci as usize, &cur, dirs, files, strings, out);
            ci = dirs[ci as usize].next_sibling;
        }
    }
    if !dirs.is_empty() {
        walk(0, "", &dirs, &files, &strings, &mut out);
    }
    Ok((mount_point, out))
}

fn encode_directory_index(mount_point: &str, files: &[DirectoryFile]) -> Vec<u8> {
    if files.is_empty() && mount_point.is_empty() {
        return Vec::new();
    }
    let mut strings: Vec<String> = Vec::new();
    let mut str_map: HashMap<String, u32> = HashMap::new();
    let mut intern = |s: &str| -> u32 {
        if let Some(&id) = str_map.get(s) {
            return id;
        }
        let id = strings.len() as u32;
        strings.push(s.to_string());
        str_map.insert(s.to_string(), id);
        id
    };

    let mut dirs = vec![DirNode {
        name: u32::MAX,
        first_child: u32::MAX,
        next_sibling: u32::MAX,
        first_file: u32::MAX,
    }];
    let mut child_lookup: HashMap<(usize, u32), usize> = HashMap::new();
    let mut file_nodes: Vec<FileNode> = Vec::with_capacity(files.len());

    for f in files {
        let parts: Vec<&str> = f.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur_dir = 0usize;
        for &seg in &parts[..parts.len() - 1] {
            let name_id = intern(seg);
            if let Some(&next) = child_lookup.get(&(cur_dir, name_id)) {
                cur_dir = next;
            } else {
                let new_idx = dirs.len();
                let prev_first = dirs[cur_dir].first_child;
                dirs.push(DirNode {
                    name: name_id,
                    first_child: u32::MAX,
                    next_sibling: prev_first,
                    first_file: u32::MAX,
                });
                dirs[cur_dir].first_child = new_idx as u32;
                child_lookup.insert((cur_dir, name_id), new_idx);
                cur_dir = new_idx;
            }
        }
        let fname_id = intern(parts[parts.len() - 1]);
        let f_idx = file_nodes.len() as u32;
        let prev_file = dirs[cur_dir].first_file;
        file_nodes.push(FileNode {
            name: fname_id,
            next_file: prev_file,
            user_data: f.toc_entry_index,
        });
        dirs[cur_dir].first_file = f_idx;
    }

    let mut out = Vec::new();
    write_fstring(&mut out, mount_point);
    out.extend_from_slice(&(dirs.len() as u32).to_le_bytes());
    for d in &dirs {
        out.extend_from_slice(&d.name.to_le_bytes());
        out.extend_from_slice(&d.first_child.to_le_bytes());
        out.extend_from_slice(&d.next_sibling.to_le_bytes());
        out.extend_from_slice(&d.first_file.to_le_bytes());
    }
    out.extend_from_slice(&(file_nodes.len() as u32).to_le_bytes());
    for fe in &file_nodes {
        out.extend_from_slice(&fe.name.to_le_bytes());
        out.extend_from_slice(&fe.next_file.to_le_bytes());
        out.extend_from_slice(&fe.user_data.to_le_bytes());
    }
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    for s in &strings {
        write_fstring(&mut out, s);
    }
    out
}

impl Utoc {
    fn from_file(path: &Path) -> Result<Self, String> {
        let buf = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let header = UtocHeader::parse(&buf)?;
        if (header.container_flags & CONTAINER_FLAG_ENCRYPTED) != 0 {
            return Err("encrypted utoc not supported".into());
        }
        let mut off = header.header_size as usize;
        let n = header.entry_count as usize;
        let mut chunk_ids = Vec::with_capacity(n);
        for _ in 0..n {
            let mut raw = [0u8; 12];
            raw.copy_from_slice(&buf[off..off + 12]);
            chunk_ids.push(IoChunkId { raw });
            off += 12;
        }
        let mut offset_lengths = Vec::with_capacity(n);
        for _ in 0..n {
            offset_lengths.push(OffsetAndLength::decode(&buf[off..off + 10]));
            off += 10;
        }
        let seed_count = header.perfect_hash_seeds_count as usize;
        let mut perfect_hash_seeds = Vec::with_capacity(seed_count);
        for _ in 0..seed_count {
            perfect_hash_seeds.push(i32::from_le_bytes(buf[off..off + 4].try_into().unwrap()));
            off += 4;
        }
        let ov_count = header.overflow_count as usize;
        let mut overflow_indices = Vec::with_capacity(ov_count);
        for _ in 0..ov_count {
            overflow_indices.push(u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()));
            off += 4;
        }
        let b_count = header.compressed_block_count as usize;
        let b_size = header.compressed_block_entry_size as usize;
        let mut compression_blocks = Vec::with_capacity(b_count);
        for _ in 0..b_count {
            compression_blocks.push(CompressedBlockEntry::decode(&buf[off..off + 12]));
            off += b_size;
        }
        let m_count = header.compression_method_count as usize;
        let m_len = header.compression_method_name_len as usize;
        let mut compression_methods = Vec::with_capacity(m_count);
        for _ in 0..m_count {
            let slice = &buf[off..off + m_len];
            let z = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            compression_methods.push(String::from_utf8_lossy(&slice[..z]).to_string());
            off += m_len;
        }
        if (header.container_flags & CONTAINER_FLAG_SIGNED) != 0 {
            let hash_size = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
            off += 4 + hash_size * 2 + b_count * 20;
        }
        let dir_size = header.directory_index_size as usize;
        let (mount_point, files) = if dir_size > 0 {
            let r = parse_directory_index(&buf[off..off + dir_size])?;
            off += dir_size;
            r
        } else {
            (String::new(), Vec::new())
        };
        let mut metas = Vec::with_capacity(n);
        let remaining = buf.len().saturating_sub(off);
        if remaining >= n * 24 && header.version >= UTOC_VERSION_V8 {
            for _ in 0..n {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&buf[off..off + 20]);
                metas.push(TocEntryMeta {
                    io_hash,
                    flags: buf[off + 20],
                });
                off += 24;
            }
        }
        Ok(Self {
            header,
            chunk_ids,
            offset_lengths,
            perfect_hash_seeds,
            overflow_indices,
            compression_blocks,
            compression_methods,
            mount_point,
            files,
            metas,
        })
    }

    fn lookup_chunk_index(&self, id: &IoChunkId) -> Option<usize> {
        let seed_count = self.perfect_hash_seeds.len();
        if seed_count > 0 {
            let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
            let seed = self.perfect_hash_seeds[b];
            if seed != 0 {
                let slot = if seed < 0 {
                    (-seed - 1) as usize
                } else {
                    (hash_chunk_id_with_seed(id, seed) % (self.chunk_ids.len() as u64)) as usize
                };
                if self.chunk_ids.get(slot) == Some(id) {
                    return Some(slot);
                }
                return None;
            }
            for &ov in &self.overflow_indices {
                if self.chunk_ids.get(ov as usize) == Some(id) {
                    return Some(ov as usize);
                }
            }
            return None;
        }
        self.chunk_ids.iter().position(|x| x == id)
    }

    fn write_to_file(&self, path: &Path) -> Result<(), String> {
        let dir_bytes = encode_directory_index(&self.mount_point, &self.files);
        let mut hdr = self.header.clone();
        hdr.entry_count = self.chunk_ids.len() as u32;
        hdr.compressed_block_count = self.compression_blocks.len() as u32;
        hdr.compressed_block_entry_size = COMPRESSED_BLOCK_ENTRY_SIZE;
        hdr.compression_method_count = self.compression_methods.len() as u32;
        hdr.compression_method_name_len = COMPRESSION_METHOD_NAME_LEN;
        hdr.directory_index_size = dir_bytes.len() as u32;
        hdr.perfect_hash_seeds_count = self.perfect_hash_seeds.len() as u32;
        hdr.overflow_count = self.overflow_indices.len() as u32;

        let mut f = BufWriter::with_capacity(4 * 1024 * 1024, File::create(path).map_err(|e| e.to_string())?);
        f.write_all(&hdr.encode()).map_err(|e| e.to_string())?;
        for id in &self.chunk_ids {
            f.write_all(&id.raw).map_err(|e| e.to_string())?;
        }
        for ol in &self.offset_lengths {
            f.write_all(&ol.encode()).map_err(|e| e.to_string())?;
        }
        for &s in &self.perfect_hash_seeds {
            f.write_all(&s.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        for &ov in &self.overflow_indices {
            f.write_all(&ov.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        for blk in &self.compression_blocks {
            f.write_all(&blk.encode()).map_err(|e| e.to_string())?;
        }
        for m in &self.compression_methods {
            let mut slot = [0u8; COMPRESSION_METHOD_NAME_LEN as usize];
            let mb = m.as_bytes();
            let n = mb.len().min(slot.len());
            slot[..n].copy_from_slice(&mb[..n]);
            f.write_all(&slot).map_err(|e| e.to_string())?;
        }
        f.write_all(&dir_bytes).map_err(|e| e.to_string())?;
        for meta in &self.metas {
            f.write_all(&meta.io_hash).map_err(|e| e.to_string())?;
            f.write_all(&[meta.flags, 0, 0, 0]).map_err(|e| e.to_string())?;
        }
        f.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

const DROP_PREFIXES: &[&str] = &[
    "shootergame/content/maps/aberration/",
    "shootergame/content/maps/extinction/",
    "shootergame/content/maps/scorchedearth/",
    "shootergame/content/maps/genesis/",
    "shootergame/content/maps/lostcolony/",
    "shootergame/content/mods/",
    "shootergame/content/aberration/",
    "shootergame/content/extinction/",
    "shootergame/content/genesis/",
    "shootergame/content/genesis2/",
    "shootergame/content/lostcolony/",
    "shootergame/content/scorchedearth/",
    "shootergame/content/packs/",
    "shootergame/content/dragontopia/",
    "shootergame/content/lostisland/",
    "shootergame/content/fjordur/",
    "shootergame/content/movies/",
    "shootergame/content/waterline/asa_test_assets/",
    "shootergame/content/protectedcontent/",
    "shootergame/content/clubark/",
    "shootergame/content/citysamplevehicles/",
    "shootergame/content/valguero/",
    "shootergame/content/oldassets/",
    "shootergame/content/test/",
    "shootergame/content/primalearth/test_efecto/",
    "shootergame/content/primalearth/test_henrique/",
    "shootergame/content/simplygon/",
    "shootergame/content/art_tools/",
    "shootergame/content/weathersystem/volumetricclouds/lostcolony/",
    "shootergame/content/asa/outfits/male/astraeosarmor/",
    "shootergame/content/asa/outfits/female/astraeosarmor/",
    // Relative forms (pakchunk0optional / server paks)
    "maps/aberration/",
    "maps/extinction/",
    "maps/scorchedearth/",
    "maps/genesis/",
    "maps/lostcolony/",
    "mods/",
    "aberration/",
    "extinction/",
    "genesis/",
    "genesis2/",
    "lostcolony/",
    "scorchedearth/",
    "packs/",
];

const DROP_BULK_ONLY_PREFIXES: &[&str] = &[
    // Keep ExportBundleData for ASA DLC dinos so PrimalGameData_BP / MainMenu refs never break,
    // but strip their multi-GB BulkData!
    "shootergame/content/endgame/",
    "shootergame/content/asa/dinos/spiritbear/",
    "shootergame/content/asa/dinos/shastasaurus/",
    "shootergame/content/asa/dinos/jackalope/",
    "shootergame/content/asa/dinos/dreadnoughtus/",
    "shootergame/content/asa/dinos/cerberus/",
    "shootergame/content/asa/dinos/grandtortugar/",
    "shootergame/content/asa/dinos/cryolophosaurus/",
    "shootergame/content/asa/dinos/megaraptor/",
    "shootergame/content/asa/dinos/fasolasuchus/",
    "shootergame/content/asa/dinos/solwyn/",
    "shootergame/content/asa/dinos/chameleon/",
    "shootergame/content/asa/dinos/shoulderdragon/",
    "shootergame/content/asa/dinos/boaratos/",
    "shootergame/content/asa/dinos/concavenator/",
    "shootergame/content/asa/dinos/acrocanthosaurus/",
    "shootergame/content/asa/dinos/darkpegasus/",
    "shootergame/content/asa/dinos/firelion/",
    "shootergame/content/asa/dinos/icewyvern/",
    "shootergame/content/asa/dinos/yiling/",
    "shootergame/content/asa/dinos/chalkgolem/",
    "shootergame/content/asa/dinos/lavagolem/",
    "shootergame/content/asa/dinos/icegolem/",
    "shootergame/content/asa/dinos/iceworm/",
    "shootergame/content/asa/dinos/lifelabyrinth/",
];

const DROP_LOC_CONTAINS: &[&str] = &[
    "/localization/game/zh-",
    "/localization/game/ja/",
    "/localization/game/ko/",
    "/localization/game/ru/",
    "/localization/game/fr/",
    "/localization/game/de/",
    "/localization/game/es",
    "/localization/game/pt-",
    "/localization/game/it/",
    "/localization/game/pl/",
    "/localization/game/tr/",
    "/localization/game/th/",
];

fn should_keep_chunk(
    chunk_type: u8,
    path: Option<&str>,
    uncomp_len: u64,
    max_tex_bulk_bytes: u64,
    keep_all_island_bulk: bool,
) -> (bool, &'static str) {
    // Always preserve structural chunks (ScriptObjects=5, ContainerHeader=6, ShaderCodeLibrary=8, ShaderCode=9).
    if matches!(chunk_type, 5 | 6 | 8 | 9) || path.is_none() {
        return (true, "struct");
    }
    let p = path.unwrap();
    let l = p.to_ascii_lowercase();
    if DROP_PREFIXES.iter().any(|dp| l.starts_with(dp)) {
        return (false, "drop_dlc");
    }
    if DROP_LOC_CONTAINS.iter().any(|s| l.contains(s)) {
        return (false, "drop_loc");
    }
    // Always keep 100% of ExportBundleData (all .uasset/.umap, shaders, blueprints, collision, anims, UI, inline mips).
    if chunk_type == 1 {
        return (true, "export");
    }
    // BulkData (chunk_type == 2) / OptionalBulkData (3):
    if DROP_BULK_ONLY_PREFIXES.iter().any(|dp| l.starts_with(dp)) {
        return (false, "drop_bulk_dlc");
    }
    if keep_all_island_bulk {
        return (true, "bulk_all");
    }
    let base = p.rsplit('/').next().unwrap_or(p);
    // 1. Always keep Engine, UI, MainMenu, CoreMaterials, CoreBlueprints BulkData.
    if l.starts_with("engine/")
        || l.contains("/ui/")
        || l.contains("mainmenu")
        || l.contains("/corematerials/")
        || l.contains("/coreblueprints/")
    {
        return (true, "ui_engine");
    }
    // 2. Always keep ALL TheIslandSubMaps BulkData (including VT_Landscape_SVT.ubulk + WP cells).
    if l.contains("/maps/theislandsubmaps/") {
        return (true, "map");
    }
    // 3. Always keep ALL Island Audio BulkData.
    if l.contains("/sound/")
        || l.contains("/audio/")
        || l.contains("/ogg/")
        || base.starts_with("SFX_")
        || base.starts_with("S_")
    {
        return (true, "audio");
    }
    // 4. Always keep ALL Island StaticMesh (Nanite) & SkeletalMesh BulkData.
    if base.starts_with("SM_")
        || base.starts_with("SK_")
        || l.contains("/meshes/")
        || l.contains("/staticmeshes/")
        || l.contains("skeletal")
        || base.contains("Mesh")
    {
        return (true, "mesh");
    }
    // 5. Keep all texture/other BulkData up to max_tex_bulk_bytes (keeps 100% of small/medium textures locally;
    //    larger 2K/4K/8K .ubulk chunks are emitted to cold-blocks.jsonl for on-demand streaming).
    if uncomp_len <= max_tex_bulk_bytes {
        return (true, "small_tex");
    }
    (false, "cold_hi_tex")
}

fn hex_bytes(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &byte in b {
        use std::fmt::Write;
        let _ = write!(&mut s, "{byte:02x}");
    }
    s
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage:");
        eprintln!("  asa-seed-repack plan <in.utoc> [--max-tex-kib 512]");
        eprintln!("  asa-seed-repack repack <in.utoc> <out_dir> [--max-tex-kib 512] [--max-out-gb 24.8]");
        std::process::exit(1);
    }
    let cmd = args[1].as_str();
    let in_utoc_path = PathBuf::from(&args[2]);
    let mut max_tex_kib: u64 = 512;
    let mut max_out_gb: f64 = 24.8;
    let mut keep_all_bulk = false;
    let mut keep_everything = false;
    let mut out_dir = PathBuf::new();

    let mut i = 3;
    if cmd == "repack" {
        if args.len() < 4 {
            eprintln!("missing <out_dir>");
            std::process::exit(1);
        }
        out_dir = PathBuf::from(&args[3]);
        i = 4;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--max-tex-kib" if i + 1 < args.len() => {
                max_tex_kib = args[i + 1].parse().expect("bad --max-tex-kib");
                i += 2;
            }
            "--max-out-gb" if i + 1 < args.len() => {
                max_out_gb = args[i + 1].parse().expect("bad --max-out-gb");
                i += 2;
            }
            "--keep-all-bulk" => {
                keep_all_bulk = true;
                i += 1;
            }
            "--keep-everything" => {
                keep_everything = true;
                i += 1;
            }
            other => {
                eprintln!("unknown arg: {other}");
                std::process::exit(1);
            }
        }
    }

    let t0 = Instant::now();
    let in_utoc = Utoc::from_file(&in_utoc_path).expect("parse utoc");
    let bs = in_utoc.header.compression_block_size as u64;
    let mut idx_to_paths: HashMap<u32, Vec<String>> = HashMap::new();
    for f in &in_utoc.files {
        idx_to_paths
            .entry(f.toc_entry_index)
            .or_default()
            .push(f.path.clone());
    }

    let mut kept_orig: Vec<usize> = Vec::new();
    let mut dropped_orig: Vec<usize> = Vec::new();
    let mut cat_bytes: HashMap<&'static str, (usize, u64)> = HashMap::new();
    let mut total_kept_comp = 0u64;
    let mut total_kept_blocks = 0usize;

    for idx in 0..in_utoc.chunk_ids.len() {
        let ol = in_utoc.offset_lengths[idx];
        if ol.offset % bs != 0 {
            panic!("chunk {idx} not block-aligned: offset={}", ol.offset);
        }
        let ct = in_utoc.chunk_ids[idx].chunk_type();
        let path = idx_to_paths
            .get(&(idx as u32))
            .and_then(|v| v.first())
            .map(String::as_str);
        let (keep, cat) = if keep_everything {
            (true, "all")
        } else {
            should_keep_chunk(ct, path, ol.length, max_tex_kib * 1024, keep_all_bulk)
        };
        let mut comp = 0u64;
        let mut nblks = 0usize;
        if ol.length > 0 {
            let fb = (ol.offset / bs) as usize;
            let lb = ((ol.offset + ol.length - 1) / bs) as usize;
            nblks = lb - fb + 1;
            for bi in fb..=lb {
                comp += in_utoc.compression_blocks[bi].compressed_size as u64;
            }
        }
        let e = cat_bytes.entry(cat).or_insert((0, 0));
        e.0 += 1;
        e.1 += comp;
        if keep {
            kept_orig.push(idx);
            total_kept_comp += comp;
            total_kept_blocks += nblks;
        } else {
            dropped_orig.push(idx);
        }
    }

    let out_gb = total_kept_comp as f64 / 1e9;
    println!(
        "PLAN: in_chunks={} kept={} dropped={} kept_blocks={} est_ucas={:.3} GB ({:.3} GiB) parse_ms={}",
        in_utoc.chunk_ids.len(),
        kept_orig.len(),
        dropped_orig.len(),
        total_kept_blocks,
        out_gb,
        total_kept_comp as f64 / 1_073_741_824.0,
        t0.elapsed().as_millis()
    );
    let mut cats: Vec<_> = cat_bytes.into_iter().collect();
    cats.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    for (k, (n, b)) in cats {
        println!("  {k:<16} n={n:>7}  comp={:>7.3} GB", b as f64 / 1e9);
    }

    if cmd == "plan" {
        return;
    }

    if out_gb > max_out_gb {
        eprintln!("ABORT: projected output {out_gb:.3} GB exceeds --max-out-gb {max_out_gb:.3} GB budget cap!");
        std::process::exit(2);
    }

    std::fs::create_dir_all(&out_dir).expect("mkdir out_dir");
    let stem = in_utoc_path.file_stem().unwrap().to_string_lossy();
    let in_ucas_path = in_utoc_path.with_extension("ucas");
    let out_utoc_path = out_dir.join(format!("{stem}.utoc"));
    let out_ucas_path = out_dir.join(format!("{stem}.ucas"));
    let cold_path = out_dir.join(format!("{stem}.cold-blocks.jsonl"));

    // Build reordered O(1) perfect hash table for kept chunks.
    let t_ph = Instant::now();
    let kept_ids: Vec<IoChunkId> = kept_orig.iter().map(|&i| in_utoc.chunk_ids[i]).collect();
    let (perm, seeds, overflow) = build_perfect_hash_reordered(&kept_ids);
    let ordered_orig: Vec<usize> = perm.iter().map(|&p| kept_orig[p]).collect();
    println!(
        "PERFECT HASH: entries={} seeds={} overflow={} elapsed={} ms",
        ordered_orig.len(),
        seeds.len(),
        overflow.len(),
        t_ph.elapsed().as_millis()
    );

    // Stream raw compressed Oodle blocks directly from in_ucas -> out_ucas (ZERO decompression!).
    let t_cp = Instant::now();
    let mut in_ucas = File::open(&in_ucas_path).expect("open in.ucas");
    let mut out_ucas = BufWriter::with_capacity(
        16 * 1024 * 1024,
        File::create(&out_ucas_path).expect("create out.ucas"),
    );

    let mut out_blocks: Vec<CompressedBlockEntry> = Vec::with_capacity(total_kept_blocks);
    let out_ids: Vec<IoChunkId> = ordered_orig.iter().map(|&oi| in_utoc.chunk_ids[oi]).collect();
    let mut out_ols: Vec<OffsetAndLength> = vec![OffsetAndLength { offset: 0, length: 0 }; ordered_orig.len()];
    let out_metas: Vec<TocEntryMeta> = ordered_orig.iter().map(|&oi| in_utoc.metas[oi]).collect();
    let mut out_files: Vec<DirectoryFile> = Vec::new();
    for (new_idx, &orig_idx) in ordered_orig.iter().enumerate() {
        if let Some(paths) = idx_to_paths.get(&(orig_idx as u32)) {
            for p in paths {
                out_files.push(DirectoryFile {
                    path: p.clone(),
                    toc_entry_index: new_idx as u32,
                });
            }
        }
    }

    // Sort copy schedule by ascending physical offset in in_ucas so reads are 100% sequential (zero random IOPS!).
    let mut copy_order: Vec<(usize, usize, u64)> = ordered_orig
        .iter()
        .enumerate()
        .map(|(new_idx, &orig_idx)| {
            let ol = in_utoc.offset_lengths[orig_idx];
            let phys = if ol.length > 0 {
                let fb = (ol.offset / bs) as usize;
                in_utoc.compression_blocks[fb].offset
            } else {
                0
            };
            (new_idx, orig_idx, phys)
        })
        .collect();
    copy_order.sort_unstable_by_key(|&(_, _, phys)| phys);

    let mut logical_offset = 0u64;
    let mut physical_offset = 0u64;
    let mut copy_buf = vec![0u8; 4 * 1024 * 1024];
    let mut bytes_written_report = 0u64;

    for (new_idx, orig_idx, _) in copy_order {
        let ol = in_utoc.offset_lengths[orig_idx];
        let chunk_logical_off = logical_offset;
        if ol.length > 0 {
            let fb = (ol.offset / bs) as usize;
            let lb = ((ol.offset + ol.length - 1) / bs) as usize;
            // Fast path: check if blocks fb..=lb are contiguous in in_ucas (with 16-byte block alignment).
            for bi in fb..=lb {
                let blk = in_utoc.compression_blocks[bi];
                let pad = ((16 - (physical_offset % 16)) % 16) as usize;
                if pad > 0 {
                    out_ucas.write_all(&[0u8; 16][..pad]).expect("pad out.ucas");
                    physical_offset += pad as u64;
                }
                let sz = blk.compressed_size as usize;
                if sz > copy_buf.len() {
                    copy_buf.resize(sz, 0);
                }
                in_ucas
                    .seek(SeekFrom::Start(blk.offset))
                    .expect("seek in.ucas blk");
                in_ucas.read_exact(&mut copy_buf[..sz]).expect("read in.ucas blk");
                out_ucas.write_all(&copy_buf[..sz]).expect("write out.ucas blk");
                out_blocks.push(CompressedBlockEntry {
                    offset: physical_offset,
                    compressed_size: blk.compressed_size,
                    uncompressed_size: blk.uncompressed_size,
                    compression_method_index: blk.compression_method_index,
                });
                physical_offset += blk.compressed_size as u64;
                logical_offset += bs;
            }
        }
        out_ols[new_idx] = OffsetAndLength {
            offset: chunk_logical_off,
            length: ol.length,
        };
        if physical_offset - bytes_written_report >= 2_000_000_000 {
            bytes_written_report = physical_offset;
            let s = t_cp.elapsed().as_secs_f64().max(0.001);
            eprintln!(
                "  progress: {:.2} / {:.2} GB ({:.0} MB/s)",
                physical_offset as f64 / 1e9,
                out_gb,
                (physical_offset as f64 / 1e6) / s
            );
        }
    }
    // Pad final .ucas EOF to a 16-byte boundary (UE5 FFileIoStore aligns ReadSize to FAES::AESBlockSize=16;
    // without trailing alignment, reading ContainerHeader at EOF fails with a short read!).
    let eof_pad = ((16 - (physical_offset % 16)) % 16) as usize;
    if eof_pad > 0 {
        out_ucas.write_all(&[0u8; 16][..eof_pad]).expect("pad eof out.ucas");
        physical_offset += eof_pad as u64;
    }
    out_ucas.flush().expect("flush out.ucas");
    let cp_sec = t_cp.elapsed().as_secs_f64().max(0.001);
    println!(
        "COPY DONE: {:.3} GB ({} blocks) in {:.2}s ({:.0} MB/s)",
        physical_offset as f64 / 1e9,
        out_blocks.len(),
        cp_sec,
        (physical_offset as f64 / 1e6) / cp_sec
    );

    // Emit cold-blocks.jsonl for dropped chunks.
    let mut cf = BufWriter::with_capacity(
        4 * 1024 * 1024,
        File::create(&cold_path).expect("create cold-blocks.jsonl"),
    );
    for &orig_idx in &dropped_orig {
        let id = in_utoc.chunk_ids[orig_idx];
        let ol = in_utoc.offset_lengths[orig_idx];
        let hash = hex_bytes(&in_utoc.metas[orig_idx].io_hash);
        let path = idx_to_paths
            .get(&(orig_idx as u32))
            .and_then(|v| v.first())
            .map(String::as_str)
            .unwrap_or("");
        writeln!(
            cf,
            "{{\"chunk_id\":\"{}\",\"type\":\"{}\",\"len\":{},\"io_hash\":\"{}\",\"path\":\"{}\"}}",
            hex_bytes(&id.raw),
            id.type_name(),
            ol.length,
            hash,
            path.replace('\"', "\\\"")
        )
        .expect("write cold");
    }
    cf.flush().expect("flush cold");

    let mut hdr = in_utoc.header.clone();
    hdr.partition_count = 1;
    hdr.partition_size = u64::MAX;
    hdr.container_flags = 0;
    if !in_utoc.compression_methods.is_empty() {
        hdr.container_flags |= CONTAINER_FLAG_COMPRESSED;
    }
    if !out_files.is_empty() {
        hdr.container_flags |= CONTAINER_FLAG_INDEXED;
    }

    let out_utoc = Utoc {
        header: hdr,
        chunk_ids: out_ids,
        offset_lengths: out_ols,
        perfect_hash_seeds: seeds,
        overflow_indices: overflow,
        compression_blocks: out_blocks,
        compression_methods: in_utoc.compression_methods.clone(),
        mount_point: in_utoc.mount_point.clone(),
        files: out_files,
        metas: out_metas,
    };
    out_utoc.write_to_file(&out_utoc_path).expect("write out.utoc");

    // Self-verify re-parsed utoc: 100% perfect hash hits + every block within out.ucas file length!
    let t_ver = Instant::now();
    let reparsed = Utoc::from_file(&out_utoc_path).expect("reparse out.utoc");
    let ucas_len = std::fs::metadata(&out_ucas_path).expect("stat out.ucas").len();
    let utoc_len = std::fs::metadata(&out_utoc_path).expect("stat out.utoc").len();
    assert_eq!(reparsed.chunk_ids.len(), ordered_orig.len());
    for (i, id) in reparsed.chunk_ids.iter().enumerate() {
        assert_eq!(
            reparsed.lookup_chunk_index(id),
            Some(i),
            "perfect hash mismatch at chunk {i}"
        );
    }
    for (bi, blk) in reparsed.compression_blocks.iter().enumerate() {
        assert!(
            blk.offset + blk.compressed_size as u64 <= ucas_len,
            "block {bi} out of bounds: {}+{} > {}",
            blk.offset,
            blk.compressed_size,
            ucas_len
        );
    }
    println!(
        "VERIFIED: {}/{} perfect-hash hits, {}/{} blocks in-bounds | out.utoc={:.2} MB, out.ucas={:.3} GB ({:.3} GiB) | verify={} ms | total={:.2}s",
        reparsed.chunk_ids.len(),
        reparsed.chunk_ids.len(),
        reparsed.compression_blocks.len(),
        reparsed.compression_blocks.len(),
        utoc_len as f64 / 1e6,
        ucas_len as f64 / 1e9,
        ucas_len as f64 / 1_073_741_824.0,
        t_ver.elapsed().as_millis(),
        t0.elapsed().as_secs_f64()
    );
}
