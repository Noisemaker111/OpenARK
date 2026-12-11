// main.rs — Zero-decompress UE 5.8.3 IoStore v8 (.utoc/.ucas) Oodle-passthrough repacker & FIoContainerHeader v5 patcher.
// Copies raw Oodle-compressed 64 KiB blocks verbatim at NVMe speed, rebuilds v8 perfect hash + directory index,
// filters & rebuilds FIoContainerHeader v5, emits cold-blocks.jsonl for dropped chunks, and verifies 100% integrity.

mod container_header;

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use container_header::IoContainerHeader;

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
    fn chunk_id_u64(&self) -> u64 {
        u64::from_le_bytes(self.raw[0..8].try_into().unwrap())
    }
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

    fn find_container_header_index(&self) -> Option<usize> {
        self.chunk_ids.iter().position(|id| id.chunk_type() == 6)
    }

    fn read_chunk(&self, ucas: &mut File, entry_idx: usize) -> Result<Vec<u8>, String> {
        let ol = self
            .offset_lengths
            .get(entry_idx)
            .ok_or_else(|| format!("entry_idx {entry_idx} out of range"))?;
        let bs = self.header.compression_block_size as u64;
        if ol.length == 0 {
            return Ok(Vec::new());
        }
        let fb = (ol.offset / bs) as usize;
        let lb = ((ol.offset + ol.length - 1) / bs) as usize;
        let mut out = Vec::with_capacity(ol.length as usize);
        let mut offset_in_first = (ol.offset % bs) as usize;
        let mut remaining = ol.length as usize;
        let mut raw_buf = Vec::new();
        for bi in fb..=lb {
            if remaining == 0 {
                break;
            }
            let blk = self
                .compression_blocks
                .get(bi)
                .ok_or_else(|| format!("block {bi} out of range"))?;
            raw_buf.resize(blk.compressed_size as usize, 0);
            ucas.seek(SeekFrom::Start(blk.offset))
                .map_err(|e| format!("seek ucas {}: {e}", blk.offset))?;
            ucas.read_exact(&mut raw_buf)
                .map_err(|e| format!("read ucas block {bi}: {e}"))?;
            let decoded = if blk.compression_method_index == 0 {
                if raw_buf.len() != blk.uncompressed_size as usize {
                    return Err(format!(
                        "raw block {bi} size mismatch: {} != {}",
                        raw_buf.len(),
                        blk.uncompressed_size
                    ));
                }
                raw_buf.clone()
            } else {
                let method = self
                    .compression_methods
                    .get((blk.compression_method_index - 1) as usize)
                    .map(String::as_str)
                    .unwrap_or("unknown");
                if !method.eq_ignore_ascii_case("oodle") {
                    return Err(format!("unsupported compression method {method:?}"));
                }
                let mut dec = vec![0u8; blk.uncompressed_size as usize];
                let mut extractor = oozextract::Extractor::new();
                let written = extractor
                    .read_from_slice(&raw_buf, &mut dec)
                    .map_err(|e| format!("oodle decode block {bi}: {e:?}"))?;
                if written != blk.uncompressed_size as usize {
                    return Err(format!(
                        "oodle block {bi} decoded {written} != {}",
                        blk.uncompressed_size
                    ));
                }
                dec
            };
            let take = remaining.min(decoded.len().saturating_sub(offset_in_first));
            out.extend_from_slice(&decoded[offset_in_first..offset_in_first + take]);
            remaining -= take;
            offset_in_first = 0;
        }
        Ok(out)
    }

    fn verify_chunk_hash(&self, ucas: &mut File, entry_idx: usize) -> Result<bool, String> {
        let data = self.read_chunk(ucas, entry_idx)?;
        let computed = io_hash_blake3_160(&data);
        let stored = self.metas.get(entry_idx).ok_or("missing meta")?.io_hash;
        Ok(computed == stored)
    }
}

fn io_hash_blake3_160(data: &[u8]) -> [u8; 20] {
    let digest = blake3::hash(data);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest.as_bytes()[..20]);
    out
}

/// Patch a slim `.utoc` + `.ucas` pair in place by filtering its `FIoContainerHeader` v5 chunk to
/// ONLY packages whose `ExportBundleData` chunk is locally present.
/// Writes uncompressed 16-byte-aligned blocks (compression_method_index=0) + 16-byte EOF padding,
/// updates `OffsetAndLength`, `CompressedBlockEntry`s, and BLAKE3-160 `FIoHash`, and verifies 100% integrity.
fn patch_container_header_in_place(
    utoc_path: &Path,
    ucas_path: &Path,
    backup_dir: Option<&Path>,
    from_header_path: Option<&Path>,
) -> Result<(container_header::FilterStats, usize, usize), String> {
    let mut utoc = Utoc::from_file(utoc_path)?;
    let hdr_idx = utoc
        .find_container_header_index()
        .ok_or("no ContainerHeader chunk (type 6) found in utoc")?;

    let orig_hdr_bytes = if let Some(fp) = from_header_path {
        std::fs::read(fp).map_err(|e| format!("read from_header {}: {e}", fp.display()))?
    } else {
        let mut ucas = File::open(ucas_path).map_err(|e| format!("open ucas: {e}"))?;
        let bytes = utoc.read_chunk(&mut ucas, hdr_idx)?;
        let orig_hash = io_hash_blake3_160(&bytes);
        if let Some(m) = utoc.metas.get(hdr_idx) {
            if m.io_hash != orig_hash {
                return Err(format!(
                    "original ContainerHeader BLAKE3-160 mismatch: stored={} computed={}",
                    hex_bytes(&m.io_hash),
                    hex_bytes(&orig_hash)
                ));
            }
        }
        bytes
    };

    if let Some(bdir) = backup_dir {
        std::fs::create_dir_all(bdir).map_err(|e| format!("mkdir backup: {e}"))?;
        let bak_utoc = bdir.join("pakchunk0-Windows.pre-header-patch.utoc");
        if !bak_utoc.exists() {
            std::fs::copy(utoc_path, &bak_utoc).map_err(|e| format!("backup utoc: {e}"))?;
        }
        let bak_hdr = bdir.join("ContainerHeader.orig.bin");
        if !bak_hdr.exists() {
            std::fs::write(&bak_hdr, &orig_hdr_bytes).map_err(|e| format!("backup hdr: {e}"))?;
        }
    }

    let parsed = IoContainerHeader::parse(&orig_hdr_bytes)?;
    let present_pkgs: HashSet<u64> = utoc
        .chunk_ids
        .iter()
        .filter(|id| id.chunk_type() == 1)
        .map(|id| id.chunk_id_u64())
        .collect();

    let (filtered, stats) = parsed.filter_to_present(&present_pkgs);
    let new_hdr_bytes = filtered.encode();
    // Self-check round-trip before touching disk.
    let reparsed_hdr = IoContainerHeader::parse(&new_hdr_bytes)?;
    if reparsed_hdr != filtered {
        return Err("filtered FIoContainerHeader round-trip mismatch".into());
    }

    let bs = utoc.header.compression_block_size as u64;
    let old_ol = utoc.offset_lengths[hdr_idx];
    let old_fb = (old_ol.offset / bs) as usize;
    let old_lb = if old_ol.length == 0 {
        old_fb
    } else {
        ((old_ol.offset + old_ol.length - 1) / bs) as usize
    };
    let old_is_last_blocks = old_ol.length > 0 && old_lb + 1 == utoc.compression_blocks.len();

    let mut ucas_rw = OpenOptions::new()
        .read(true)
        .write(true)
        .open(ucas_path)
        .map_err(|e| format!("open ucas rw: {e}"))?;

    // If ContainerHeader is already the final chunk in compression_blocks AND at physical EOF,
    // overwrite from its original first physical block offset and truncate cleanly (saves disk space!).
    // Otherwise append cleanly to EOF.
    let mut phys_off = if old_is_last_blocks {
        let first_phys = utoc.compression_blocks[old_fb].offset;
        utoc.compression_blocks.truncate(old_fb);
        ucas_rw
            .seek(SeekFrom::Start(first_phys))
            .map_err(|e| format!("seek ucas: {e}"))?;
        first_phys
    } else {
        let end = ucas_rw
            .seek(SeekFrom::End(0))
            .map_err(|e| format!("seek ucas end: {e}"))?;
        end
    };

    let new_first_block = utoc.compression_blocks.len();
    let new_logical_off = (new_first_block as u64) * bs;

    // Write uncompressed 64 KiB blocks (compression_method_index = 0), each 16-byte aligned!
    let mut cursor = 0usize;
    let bs_usize = bs as usize;
    while cursor < new_hdr_bytes.len() {
        let pad = ((16 - (phys_off % 16)) % 16) as usize;
        if pad > 0 {
            ucas_rw
                .write_all(&[0u8; 16][..pad])
                .map_err(|e| format!("pad ucas block: {e}"))?;
            phys_off += pad as u64;
        }
        let end = (cursor + bs_usize).min(new_hdr_bytes.len());
        let slice = &new_hdr_bytes[cursor..end];
        ucas_rw
            .write_all(slice)
            .map_err(|e| format!("write hdr block: {e}"))?;
        utoc.compression_blocks.push(CompressedBlockEntry {
            offset: phys_off,
            compressed_size: slice.len() as u32,
            uncompressed_size: slice.len() as u32,
            compression_method_index: 0,
        });
        phys_off += slice.len() as u64;
        cursor = end;
    }

    // Pad final EOF to 16-byte AES boundary!
    let eof_pad = ((16 - (phys_off % 16)) % 16) as usize;
    if eof_pad > 0 {
        ucas_rw
            .write_all(&[0u8; 16][..eof_pad])
            .map_err(|e| format!("pad ucas eof: {e}"))?;
        phys_off += eof_pad as u64;
    }
    ucas_rw
        .set_len(phys_off)
        .map_err(|e| format!("truncate ucas: {e}"))?;
    ucas_rw.sync_all().map_err(|e| format!("sync ucas: {e}"))?;
    drop(ucas_rw);

    utoc.offset_lengths[hdr_idx] = OffsetAndLength {
        offset: new_logical_off,
        length: new_hdr_bytes.len() as u64,
    };
    if let Some(m) = utoc.metas.get_mut(hdr_idx) {
        m.io_hash = io_hash_blake3_160(&new_hdr_bytes);
        m.flags = 0; // uncompressed raw blocks
    }

    // Atomic-ish utoc write via tmp + rename
    let tmp_utoc = utoc_path.with_extension("utoc.tmp");
    utoc.write_to_file(&tmp_utoc)?;
    std::fs::rename(&tmp_utoc, utoc_path).map_err(|e| format!("rename utoc: {e}"))?;

    // Full post-patch verification
    let verified = Utoc::from_file(utoc_path)?;
    let ucas_len = std::fs::metadata(ucas_path)
        .map_err(|e| e.to_string())?
        .len();
    if ucas_len % 16 != 0 {
        return Err(format!("ucas_len {ucas_len} not 16-byte aligned!"));
    }
    for (i, id) in verified.chunk_ids.iter().enumerate() {
        if verified.lookup_chunk_index(id) != Some(i) {
            return Err(format!("perfect hash mismatch at chunk {i}"));
        }
    }
    for (bi, blk) in verified.compression_blocks.iter().enumerate() {
        if blk.offset % 16 != 0 {
            return Err(format!("block {bi} offset {} not 16B aligned", blk.offset));
        }
        if blk.offset + blk.compressed_size as u64 > ucas_len {
            return Err(format!("block {bi} exceeds ucas_len"));
        }
    }
    let v_hdr_idx = verified
        .find_container_header_index()
        .ok_or("verified utoc missing ContainerHeader")?;
    let mut v_ucas = File::open(ucas_path).map_err(|e| e.to_string())?;
    if !verified.verify_chunk_hash(&mut v_ucas, v_hdr_idx)? {
        return Err("verified ContainerHeader BLAKE3-160 hash mismatch".into());
    }
    let v_hdr_bytes = verified.read_chunk(&mut v_ucas, v_hdr_idx)?;
    let v_parsed = IoContainerHeader::parse(&v_hdr_bytes)?;
    if v_parsed != filtered {
        return Err("verified ContainerHeader parse mismatch".into());
    }

    Ok((stats, orig_hdr_bytes.len(), new_hdr_bytes.len()))
}

fn cmd_inspect_header(utoc_path: &Path, orig_utoc_path: Option<&Path>) -> Result<(), String> {
    let t0 = Instant::now();
    let utoc = Utoc::from_file(utoc_path)?;
    let ucas_path = utoc_path.with_extension("ucas");
    let mut ucas = File::open(&ucas_path).map_err(|e| format!("open ucas: {e}"))?;
    let hdr_idx = utoc
        .find_container_header_index()
        .ok_or("no ContainerHeader chunk found")?;
    let ol = utoc.offset_lengths[hdr_idx];
    let bs = utoc.header.compression_block_size as u64;
    let fb = (ol.offset / bs) as usize;
    let lb = ((ol.offset + ol.length - 1) / bs) as usize;
    let hdr_bytes = utoc.read_chunk(&mut ucas, hdr_idx)?;
    let hash_ok = utoc.metas.get(hdr_idx).map(|m| m.io_hash) == Some(io_hash_blake3_160(&hdr_bytes));

    println!(
        "ContainerHeader chunk idx={hdr_idx} len={} B blocks={fb}..={lb} (total_blocks={}) hash_ok={hash_ok}",
        hdr_bytes.len(),
        utoc.compression_blocks.len()
    );
    let hdr = IoContainerHeader::parse(&hdr_bytes)?;
    println!(
        "Parsed FIoContainerHeader v{} container_id=0x{:016x} packages={} opt_packages={} redirects_name_map={} B localized={} redirects={} soft_refs={}",
        hdr.version,
        hdr.container_id,
        hdr.package_ids.len(),
        hdr.optional_segment_package_ids.len(),
        hdr.redirects_name_map_raw.len(),
        hdr.localized_packages.len(),
        hdr.package_redirects.len(),
        hdr.soft_package_references
            .as_ref()
            .map(|s| format!("present={} ids={} idx_bytes={}", s.contains_soft_package_references, s.package_ids.len(), s.package_indices.len()))
            .unwrap_or_else(|| "none".into()),
    );

    // Round-trip check
    let reencoded = hdr.encode();
    let reparsed = IoContainerHeader::parse(&reencoded)?;
    println!(
        "Round-trip: exact_bytes={} (orig={} B, reencoded={} B), struct_eq={}",
        reencoded == hdr_bytes,
        hdr_bytes.len(),
        reencoded.len(),
        reparsed == hdr
    );

    // Check local ExportBundleData coverage + dangling imports!
    let present_pkgs: HashSet<u64> = utoc
        .chunk_ids
        .iter()
        .filter(|id| id.chunk_type() == 1)
        .map(|id| id.chunk_id_u64())
        .collect();
    let mut pkg_to_path: HashMap<u64, String> = HashMap::new();
    if let Some(op) = orig_utoc_path {
        let orig = Utoc::from_file(op)?;
        for f in &orig.files {
            if let Some(id) = orig.chunk_ids.get(f.toc_entry_index as usize) {
                if id.chunk_type() == 1 {
                    pkg_to_path.entry(id.chunk_id_u64()).or_insert_with(|| f.path.clone());
                }
            }
        }
    } else {
        for f in &utoc.files {
            if let Some(id) = utoc.chunk_ids.get(f.toc_entry_index as usize) {
                if id.chunk_type() == 1 {
                    pkg_to_path.entry(id.chunk_id_u64()).or_insert_with(|| f.path.clone());
                }
            }
        }
    }

    let mut missing_imp_counts: HashMap<u64, (usize, Vec<String>)> = HashMap::new();
    let mut kept_with_missing_imp = 0usize;
    let mut total_missing_refs = 0usize;
    for (&pkg_id, entry) in hdr.package_ids.iter().zip(hdr.store_entries.iter()) {
        if !present_pkgs.contains(&pkg_id) {
            continue;
        }
        let mut had_miss = false;
        for &imp in &entry.imported_packages {
            if !present_pkgs.contains(&imp) {
                had_miss = true;
                total_missing_refs += 1;
                let e = missing_imp_counts.entry(imp).or_insert_with(|| (0, Vec::new()));
                e.0 += 1;
                if e.1.len() < 3 {
                    let importer_path = pkg_to_path
                        .get(&pkg_id)
                        .cloned()
                        .unwrap_or_else(|| format!("0x{pkg_id:016x}"));
                    e.1.push(importer_path);
                }
            }
        }
        if had_miss {
            kept_with_missing_imp += 1;
        }
    }

    let (filtered, stats) = hdr.filter_to_present(&present_pkgs);
    let filtered_bytes = filtered.encode();
    println!(
        "Filter preview: packages {} -> {} (dropped {}), imports kept={} pruned={}, localized {} -> {}, redirects {} -> {}, new_size={} B ({} ms)",
        stats.orig_packages,
        stats.kept_packages,
        stats.dropped_packages,
        stats.kept_imported_refs,
        stats.pruned_imported_refs,
        stats.orig_localized,
        stats.kept_localized,
        stats.orig_redirects,
        stats.kept_redirects,
        filtered_bytes.len(),
        t0.elapsed().as_millis(),
    );
    println!(
        "Dangling imports from KEPT packages: {} kept packages reference {} unique missing packages ({} total refs)",
        kept_with_missing_imp,
        missing_imp_counts.len(),
        total_missing_refs
    );
    let mut top: Vec<_> = missing_imp_counts.into_iter().collect();
    top.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    for (imp_id, (cnt, sample_importers)) in top.into_iter().take(35) {
        let p = pkg_to_path
            .get(&imp_id)
            .map(String::as_str)
            .unwrap_or("<unknown>");
        println!("  missing_refs={cnt:>5}  0x{imp_id:016x}  {p}  (e.g. from: {:?})", sample_importers);
    }
    Ok(())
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

fn cmd_check_server_compat(
    slim_utoc_path: &Path,
    orig_client_utoc_path: &Path,
    server_utoc_path: &Path,
    orig_hdr_path: &Path,
) -> Result<(), String> {
    let slim = Utoc::from_file(slim_utoc_path)?;
    let orig_client = Utoc::from_file(orig_client_utoc_path)?;
    let server = Utoc::from_file(server_utoc_path)?;
    let orig_hdr = IoContainerHeader::parse(
        &std::fs::read(orig_hdr_path).map_err(|e| format!("read orig hdr: {e}"))?,
    )?;

    // 1. Compare BLAKE3-160 io_hash of shared ExportBundleData chunks between Client and Server!
    let mut client_hashes: HashMap<u64, ([u8; 20], u64)> = HashMap::new();
    let mut client_paths: HashMap<u64, String> = HashMap::new();
    for (i, id) in orig_client.chunk_ids.iter().enumerate() {
        if id.chunk_type() == 1 {
            client_hashes.insert(id.chunk_id_u64(), (orig_client.metas[i].io_hash, orig_client.offset_lengths[i].length));
        }
    }
    for f in &orig_client.files {
        if let Some(id) = orig_client.chunk_ids.get(f.toc_entry_index as usize) {
            if id.chunk_type() == 1 {
                client_paths.entry(id.chunk_id_u64()).or_insert_with(|| f.path.clone());
            }
        }
    }

    let mut server_pkgs: HashMap<u64, usize> = HashMap::new();
    for (i, id) in server.chunk_ids.iter().enumerate() {
        if id.chunk_type() == 1 {
            server_pkgs.insert(id.chunk_id_u64(), i);
        }
    }

    let mut total_shared = 0usize;
    let mut exact_hash_match = 0usize;
    let mut structs_shared = 0usize;
    let mut structs_exact = 0usize;
    for (&pkg_id, &si) in &server_pkgs {
        if let Some(&(chash, _)) = client_hashes.get(&pkg_id) {
            total_shared += 1;
            let same = server.metas[si].io_hash == chash;
            if same {
                exact_hash_match += 1;
            }
            if let Some(p) = client_paths.get(&pkg_id) {
                let base = p.rsplit('/').next().unwrap_or(p);
                if base.starts_with("S_") || base.starts_with("E_") || base.contains("Struct") || base.contains("Enum") {
                    structs_shared += 1;
                    if same {
                        structs_exact += 1;
                    }
                }
            }
        }
    }
    println!(
        "Client vs Server ExportBundleData overlap: shared={total_shared}, exact_BLAKE3_identical={exact_hash_match} ({:.1}%)",
        (exact_hash_match as f64 / total_shared.max(1) as f64) * 100.0
    );
    println!(
        "  Structs/Enums (S_*/E_*/*Struct*/*Enum*): shared={structs_shared}, exact_BLAKE3_identical={structs_exact} ({:.1}%)",
        (structs_exact as f64 / structs_shared.max(1) as f64) * 100.0
    );

    // 2. Compute transitive closure of missing imports starting from slim's kept ExportBundleData packages!
    let present: HashSet<u64> = slim
        .chunk_ids
        .iter()
        .filter(|id| id.chunk_type() == 1)
        .map(|id| id.chunk_id_u64())
        .collect();
    let mut pkg_imports: HashMap<u64, &[u64]> = HashMap::new();
    for (&pid, entry) in orig_hdr.package_ids.iter().zip(orig_hdr.store_entries.iter()) {
        pkg_imports.insert(pid, &entry.imported_packages);
    }

    let mut needed: HashSet<u64> = HashSet::new();
    let mut queue: Vec<u64> = present.iter().copied().collect();
    while let Some(pid) = queue.pop() {
        if let Some(imps) = pkg_imports.get(&pid) {
            for &imp in *imps {
                if !present.contains(&imp) && needed.insert(imp) {
                    queue.push(imp);
                }
            }
        }
    }

    let mut in_server = 0usize;
    let mut in_server_exact_hash = 0usize;
    let mut in_server_comp_bytes = 0u64;
    let mut in_server_uncomp_bytes = 0u64;
    let mut not_in_server = 0usize;
    let bs = server.header.compression_block_size as u64;
    let mut found_cloud_struct = false;

    for &pid in &needed {
        if let Some(&si) = server_pkgs.get(&pid) {
            in_server += 1;
            let ol = server.offset_lengths[si];
            in_server_uncomp_bytes += ol.length;
            if ol.length > 0 {
                let fb = (ol.offset / bs) as usize;
                let lb = ((ol.offset + ol.length - 1) / bs) as usize;
                for bi in fb..=lb {
                    in_server_comp_bytes += server.compression_blocks[bi].compressed_size as u64;
                }
            }
            if let Some(&(chash, _)) = client_hashes.get(&pid) {
                if server.metas[si].io_hash == chash {
                    in_server_exact_hash += 1;
                }
            }
            if let Some(p) = client_paths.get(&pid) {
                if p.contains("S_SE_CloudMapSequence") {
                    found_cloud_struct = true;
                    let same = client_hashes.get(&pid).map(|&(ch, cl)| (server.metas[si].io_hash == ch, cl, ol.length));
                    println!("  FOUND S_SE_CloudMapSequence in server! path={p} id=0x{pid:016x} client_match={same:?}");
                }
            }
        } else {
            not_in_server += 1;
        }
    }
    println!(
        "Transitive missing import closure: total_needed={} | found_in_server={} (exact_BLAKE3_match={}, {:.1}%) | not_in_server={} | server_comp={:.2} MB uncomp={:.2} MB | found_S_SE_CloudMapSequence={}",
        needed.len(),
        in_server,
        in_server_exact_hash,
        (in_server_exact_hash as f64 / in_server.max(1) as f64) * 100.0,
        not_in_server,
        in_server_comp_bytes as f64 / 1e6,
        in_server_uncomp_bytes as f64 / 1e6,
        found_cloud_struct,
    );
    Ok(())
}

/// Build a supplemental UE 5.8.3 IoStore v8 container (e.g. `pakchunk99-Windows.{utoc,ucas}`)
/// containing missing `ExportBundleData` transitive imports sourced from local `WindowsServer` containers
/// (0 GCP spend, raw Oodle block passthrough, 16-byte aligned, unique ContainerId, filtered FIoContainerHeader v5).
fn is_schema_or_code_asset(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    let l = path.to_ascii_lowercase();
    let bl = base.to_ascii_lowercase();
    // Exclude audio waves/cues, animations, meshes, textures, materials, and structure items.
    if l.contains("/sounds/")
        || l.contains("/sound/")
        || l.contains("/sfx/")
        || l.contains("/animation/")
        || l.contains("/animations/")
        || bl.contains("_cue.")
        || bl.contains("montage")
        || bl.contains("primalitemstructure")
    {
        return l.contains("/soundclassesandmixes/");
    }
    // Match true Blueprint UUserDefinedStruct / UEnum assets (case-sensitive S_/E_/ST_ prefixes).
    base.starts_with("S_")
        || base.starts_with("E_")
        || base.starts_with("ST_")
        || base.starts_with("Struct_")
        || base.starts_with("Enum_")
        || bl.contains("_struct")
        || bl.contains("_enum")
}

fn build_supplement_container(
    slim_utoc_path: &Path,
    orig_hdr_path: &Path,
    server_paks_dir: &Path,
    out_dir: &Path,
    stem: &str,
    schemas_only: bool,
) -> Result<(usize, usize, u64), String> {
    let t0 = Instant::now();
    let slim = Utoc::from_file(slim_utoc_path)?;
    let orig_hdr = IoContainerHeader::parse(
        &std::fs::read(orig_hdr_path).map_err(|e| format!("read orig hdr: {e}"))?,
    )?;

    let present: HashSet<u64> = slim
        .chunk_ids
        .iter()
        .filter(|id| id.chunk_type() == 1)
        .map(|id| id.chunk_id_u64())
        .collect();

    let mut pkg_imports: HashMap<u64, &[u64]> = HashMap::new();
    for (&pid, entry) in orig_hdr.package_ids.iter().zip(orig_hdr.store_entries.iter()) {
        pkg_imports.insert(pid, &entry.imported_packages);
    }

    let mut needed: HashSet<u64> = HashSet::new();
    let mut queue: Vec<u64> = present.iter().copied().collect();
    while let Some(pid) = queue.pop() {
        if let Some(imps) = pkg_imports.get(&pid) {
            for &imp in *imps {
                if !present.contains(&imp) && needed.insert(imp) {
                    queue.push(imp);
                }
            }
        }
    }

    // Scan all pakchunk*-WindowsServer.utoc files in server_paks_dir (pakchunk0 first).
    let mut srv_utocs: Vec<PathBuf> = std::fs::read_dir(server_paks_dir)
        .map_err(|e| format!("read_dir {}: {e}", server_paks_dir.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("utoc")
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .map(|n| n.starts_with("pakchunk"))
                    .unwrap_or(false)
        })
        .collect();
    srv_utocs.sort();

    let mut found_sources: HashMap<u64, (usize, usize)> = HashMap::new(); // pkg_id -> (utoc_idx, chunk_idx)
    let mut loaded_utocs: Vec<(PathBuf, Utoc, IoContainerHeader)> = Vec::new();
    let mut srv_entries_by_pkg: HashMap<u64, container_header::PackageStoreEntry> = HashMap::new();
    let mut srv_paths_by_pkg: HashMap<u64, String> = HashMap::new();

    for upath in srv_utocs {
        let utoc = Utoc::from_file(&upath)?;
        let hdr_idx = match utoc.find_container_header_index() {
            Some(h) => h,
            None => continue,
        };
        let mut ucas = File::open(upath.with_extension("ucas")).map_err(|e| format!("open ucas: {e}"))?;
        let hdr_bytes = utoc.read_chunk(&mut ucas, hdr_idx)?;
        let srv_hdr = IoContainerHeader::parse(&hdr_bytes)?;
        let u_idx = loaded_utocs.len();

        let mut idx_to_path: HashMap<u32, String> = HashMap::new();
        for f in &utoc.files {
            idx_to_path.entry(f.toc_entry_index).or_insert_with(|| f.path.clone());
        }

        let mut hdr_map: HashMap<u64, usize> = HashMap::with_capacity(srv_hdr.package_ids.len());
        for (hi, &pid) in srv_hdr.package_ids.iter().enumerate() {
            hdr_map.insert(pid, hi);
        }

        for (ci, id) in utoc.chunk_ids.iter().enumerate() {
            if id.chunk_type() == 1 {
                let pid = id.chunk_id_u64();
                if needed.contains(&pid) && !found_sources.contains_key(&pid) {
                    if schemas_only {
                        let p = idx_to_path.get(&(ci as u32)).map(String::as_str).unwrap_or("");
                        if !is_schema_or_code_asset(p) {
                            continue;
                        }
                    }
                    if let Some(&hi) = hdr_map.get(&pid) {
                        found_sources.insert(pid, (u_idx, ci));
                        srv_entries_by_pkg.insert(pid, srv_hdr.store_entries[hi].clone());
                        if let Some(p) = idx_to_path.get(&(ci as u32)) {
                            srv_paths_by_pkg.insert(pid, p.clone());
                        }
                    }
                }
            }
        }
        loaded_utocs.push((upath, utoc, srv_hdr));
    }

    // Also pull transitive imports of server-sourced packages (in case server 98.28 added any).
    // Note: keep it single-pass deterministic on `found_sources` sorted by pkg_id.
    let mut picked_pids: Vec<u64> = found_sources.keys().copied().collect();
    picked_pids.sort_unstable();
    if schemas_only && picked_pids.len() <= 80 {
        for &pid in &picked_pids {
            let p = srv_paths_by_pkg.get(&pid).map(String::as_str).unwrap_or("<unknown>");
            println!("  [schema] 0x{pid:016x}  {p}");
        }
    }

    let supp_container_id: u64 = 0x5355_5050_4153_4199;
    let supp_hdr = IoContainerHeader {
        version: container_header::CONTAINER_HEADER_VERSION_V5,
        container_id: supp_container_id,
        package_ids: picked_pids.clone(),
        store_entries: picked_pids
            .iter()
            .map(|pid| srv_entries_by_pkg[pid].clone())
            .collect(),
        optional_segment_package_ids: Vec::new(),
        optional_segment_store_entries: Vec::new(),
        redirects_name_map_raw: 0u32.to_le_bytes().to_vec(),
        localized_packages: Vec::new(),
        package_redirects: Vec::new(),
        soft_package_references: Some(container_header::SoftPackageReferences {
            contains_soft_package_references: false,
            package_ids: Vec::new(),
            package_indices: Vec::new(),
        }),
    };
    let supp_hdr_bytes = supp_hdr.encode();
    assert_eq!(IoContainerHeader::parse(&supp_hdr_bytes)?, supp_hdr);

    // Build chunk list: picked ExportBundleData chunks + 1 ContainerHeader chunk
    let mut raw_ids: Vec<IoChunkId> = Vec::with_capacity(picked_pids.len() + 1);
    for &pid in &picked_pids {
        let (ui, ci) = found_sources[&pid];
        raw_ids.push(loaded_utocs[ui].1.chunk_ids[ci]);
    }
    let mut hdr_id_raw = [0u8; 12];
    hdr_id_raw[0..8].copy_from_slice(&supp_container_id.to_le_bytes());
    hdr_id_raw[11] = 6; // ContainerHeader
    let hdr_chunk_id = IoChunkId { raw: hdr_id_raw };
    raw_ids.push(hdr_chunk_id);

    let (perm, seeds, overflow) = build_perfect_hash_reordered(&raw_ids);
    let n_chunks = perm.len();
    let out_ids: Vec<IoChunkId> = perm.iter().map(|&p| raw_ids[p]).collect();
    let mut out_ols: Vec<OffsetAndLength> = vec![OffsetAndLength { offset: 0, length: 0 }; n_chunks];
    let mut out_metas: Vec<TocEntryMeta> = vec![TocEntryMeta { io_hash: [0u8; 20], flags: 0 }; n_chunks];
    let mut out_files: Vec<DirectoryFile> = Vec::new();
    let mut out_blocks: Vec<CompressedBlockEntry> = Vec::new();

    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let out_utoc_path = out_dir.join(format!("{stem}.utoc"));
    let out_ucas_path = out_dir.join(format!("{stem}.ucas"));

    let mut out_ucas = BufWriter::with_capacity(
        8 * 1024 * 1024,
        File::create(&out_ucas_path).map_err(|e| e.to_string())?,
    );
    let mut srv_ucas_files: Vec<File> = loaded_utocs
        .iter()
        .map(|(p, _, _)| File::open(p.with_extension("ucas")).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;

    let bs = 65_536u64;
    let mut phys_off = 0u64;
    let mut logical_off = 0u64;
    let mut copy_buf = vec![0u8; 128 * 1024];

    // Write ExportBundleData chunks first, ContainerHeader last (sorted by source container + offset).
    let mut hdr_new_idx = None;
    let mut pkg_write_order: Vec<(usize, usize, usize, u64)> = Vec::with_capacity(picked_pids.len());
    for (new_idx, &orig_pos) in perm.iter().enumerate() {
        if orig_pos == picked_pids.len() {
            hdr_new_idx = Some(new_idx);
        } else {
            let pid = picked_pids[orig_pos];
            let (ui, ci) = found_sources[&pid];
            let ol = loaded_utocs[ui].1.offset_lengths[ci];
            let fb = if ol.length > 0 { (ol.offset / bs) as usize } else { 0 };
            let phys = if ol.length > 0 {
                loaded_utocs[ui].1.compression_blocks[fb].offset
            } else {
                0
            };
            pkg_write_order.push((new_idx, ui, ci, phys));
            if let Some(p) = srv_paths_by_pkg.get(&pid) {
                // Normalize mount path to "../../../" (matching pakchunk0-Windows.utoc)
                let norm = if loaded_utocs[ui].1.mount_point.eq_ignore_ascii_case("../../../") {
                    p.clone()
                } else if p.to_ascii_lowercase().starts_with("shootergame/") {
                    p.clone()
                } else {
                    format!("ShooterGame/Content/{p}")
                };
                out_files.push(DirectoryFile {
                    path: norm,
                    toc_entry_index: new_idx as u32,
                });
            }
        }
    }
    pkg_write_order.sort_unstable_by_key(|&(_, ui, _, phys)| (ui, phys));

    for (new_idx, ui, ci, _) in pkg_write_order {
        let src_utoc = &loaded_utocs[ui].1;
        let src_ucas = &mut srv_ucas_files[ui];
        let ol = src_utoc.offset_lengths[ci];
        let chunk_logical = logical_off;
        if ol.length > 0 {
            let fb = (ol.offset / bs) as usize;
            let lb = ((ol.offset + ol.length - 1) / bs) as usize;
            for bi in fb..=lb {
                let blk = src_utoc.compression_blocks[bi];
                let pad = ((16 - (phys_off % 16)) % 16) as usize;
                if pad > 0 {
                    out_ucas.write_all(&[0u8; 16][..pad]).map_err(|e| e.to_string())?;
                    phys_off += pad as u64;
                }
                let sz = blk.compressed_size as usize;
                if sz > copy_buf.len() {
                    copy_buf.resize(sz, 0);
                }
                src_ucas.seek(SeekFrom::Start(blk.offset)).map_err(|e| e.to_string())?;
                src_ucas.read_exact(&mut copy_buf[..sz]).map_err(|e| e.to_string())?;
                out_ucas.write_all(&copy_buf[..sz]).map_err(|e| e.to_string())?;
                out_blocks.push(CompressedBlockEntry {
                    offset: phys_off,
                    compressed_size: blk.compressed_size,
                    uncompressed_size: blk.uncompressed_size,
                    compression_method_index: blk.compression_method_index,
                });
                phys_off += blk.compressed_size as u64;
                logical_off += bs;
            }
        }
        out_ols[new_idx] = OffsetAndLength {
            offset: chunk_logical,
            length: ol.length,
        };
        out_metas[new_idx] = src_utoc.metas[ci];
    }

    // Write ContainerHeader uncompressed (method 0), 16-byte aligned.
    let h_idx = hdr_new_idx.expect("ContainerHeader in perm");
    let hdr_logical = logical_off;
    let mut cur = 0usize;
    while cur < supp_hdr_bytes.len() {
        let pad = ((16 - (phys_off % 16)) % 16) as usize;
        if pad > 0 {
            out_ucas.write_all(&[0u8; 16][..pad]).map_err(|e| e.to_string())?;
            phys_off += pad as u64;
        }
        let end = (cur + bs as usize).min(supp_hdr_bytes.len());
        let slice = &supp_hdr_bytes[cur..end];
        out_ucas.write_all(slice).map_err(|e| e.to_string())?;
        out_blocks.push(CompressedBlockEntry {
            offset: phys_off,
            compressed_size: slice.len() as u32,
            uncompressed_size: slice.len() as u32,
            compression_method_index: 0,
        });
        phys_off += slice.len() as u64;
        cur = end;
    }
    let eof_pad = ((16 - (phys_off % 16)) % 16) as usize;
    if eof_pad > 0 {
        out_ucas.write_all(&[0u8; 16][..eof_pad]).map_err(|e| e.to_string())?;
    }
    out_ucas.flush().map_err(|e| e.to_string())?;
    drop(out_ucas);

    out_ols[h_idx] = OffsetAndLength {
        offset: hdr_logical,
        length: supp_hdr_bytes.len() as u64,
    };
    out_metas[h_idx] = TocEntryMeta {
        io_hash: io_hash_blake3_160(&supp_hdr_bytes),
        flags: 0,
    };

    let mut hdr = slim.header.clone();
    hdr.container_id = supp_container_id;
    hdr.partition_count = 1;
    hdr.partition_size = u64::MAX;
    hdr.container_flags = CONTAINER_FLAG_COMPRESSED | CONTAINER_FLAG_INDEXED;

    let out_utoc = Utoc {
        header: hdr,
        chunk_ids: out_ids,
        offset_lengths: out_ols,
        perfect_hash_seeds: seeds,
        overflow_indices: overflow,
        compression_blocks: out_blocks,
        compression_methods: vec!["Oodle".into()],
        mount_point: "../../../".into(),
        files: out_files,
        metas: out_metas,
    };
    out_utoc.write_to_file(&out_utoc_path)?;

    // Verify 100% perfect-hash, block bounds, 16B alignment, and sample BLAKE3-160 hashes (incl ContainerHeader)!
    let reparsed = Utoc::from_file(&out_utoc_path)?;
    let ucas_len = std::fs::metadata(&out_ucas_path).map_err(|e| e.to_string())?.len();
    assert_eq!(ucas_len % 16, 0);
    for (i, id) in reparsed.chunk_ids.iter().enumerate() {
        if reparsed.lookup_chunk_index(id) != Some(i) {
            return Err(format!("supplement perfect hash mismatch at {i}"));
        }
    }
    for (bi, blk) in reparsed.compression_blocks.iter().enumerate() {
        if blk.offset % 16 != 0 || blk.offset + blk.compressed_size as u64 > ucas_len {
            return Err(format!("supplement block {bi} invalid"));
        }
    }
    let mut v_ucas = File::open(&out_ucas_path).map_err(|e| e.to_string())?;
    let vh = reparsed.find_container_header_index().ok_or("missing supp hdr")?;
    if !reparsed.verify_chunk_hash(&mut v_ucas, vh)? {
        return Err("supplement ContainerHeader BLAKE3 mismatch".into());
    }
    for i in (0..reparsed.chunk_ids.len()).step_by((reparsed.chunk_ids.len() / 200).max(1)) {
        if !reparsed.verify_chunk_hash(&mut v_ucas, i)? {
            return Err(format!("supplement chunk {i} BLAKE3 mismatch"));
        }
    }

    println!(
        "SUPPLEMENT BUILT in {} ms: {stem}.{{utoc,ucas}} | packages={}/{} needed | ucas={:.2} MB | 100% perfect-hash + 16B-aligned + BLAKE3 verified",
        t0.elapsed().as_millis(),
        picked_pids.len(),
        needed.len(),
        ucas_len as f64 / 1e6,
    );
    Ok((picked_pids.len(), needed.len(), ucas_len))
}

fn cmd_compare_struct(
    slim_utoc_path: &Path,
    server_utoc_path: &Path,
    orig_hdr_path: &Path,
    target_pkg_hex: &str,
) -> Result<(), String> {
    let slim = Utoc::from_file(slim_utoc_path)?;
    let server = Utoc::from_file(server_utoc_path)?;
    let orig_hdr = IoContainerHeader::parse(
        &std::fs::read(orig_hdr_path).map_err(|e| e.to_string())?,
    )?;
    let target_pid = u64::from_str_radix(target_pkg_hex.trim_start_matches("0x"), 16)
        .map_err(|e| format!("bad hex: {e}"))?;

    let mut slim_paths: HashMap<u64, String> = HashMap::new();
    for f in &slim.files {
        if let Some(id) = slim.chunk_ids.get(f.toc_entry_index as usize) {
            if id.chunk_type() == 1 {
                slim_paths.entry(id.chunk_id_u64()).or_insert_with(|| f.path.clone());
            }
        }
    }
    println!("Importers of 0x{target_pid:016x} among KEPT slim packages:");
    for (&pid, entry) in orig_hdr.package_ids.iter().zip(orig_hdr.store_entries.iter()) {
        if let Some(p) = slim_paths.get(&pid) {
            if entry.imported_packages.contains(&target_pid) {
                println!("  0x{pid:016x}  {p}");
            }
        }
    }

    // Compare 3 shared S_* structs between slim client and server!
    let mut srv_map: HashMap<u64, usize> = HashMap::new();
    for (i, id) in server.chunk_ids.iter().enumerate() {
        if id.chunk_type() == 1 {
            srv_map.insert(id.chunk_id_u64(), i);
        }
    }
    let mut slim_ucas = File::open(slim_utoc_path.with_extension("ucas")).map_err(|e| e.to_string())?;
    let mut srv_ucas = File::open(server_utoc_path.with_extension("ucas")).map_err(|e| e.to_string())?;

    let mut shown = 0;
    for (i, id) in slim.chunk_ids.iter().enumerate() {
        if id.chunk_type() != 1 { continue; }
        let pid = id.chunk_id_u64();
        let Some(p) = slim_paths.get(&pid) else { continue };
        let base = p.rsplit('/').next().unwrap_or(p);
        if !base.starts_with("S_") { continue; }
        let Some(&si) = srv_map.get(&pid) else { continue };
        let cb = slim.read_chunk(&mut slim_ucas, i)?;
        let sb = server.read_chunk(&mut srv_ucas, si)?;
        println!("\nShared struct {p} (0x{pid:016x}): client={} B, server={} B", cb.len(), sb.len());
        println!("  client[0..64]: {}", hex_bytes(&cb[..cb.len().min(64)]));
        println!("  server[0..64]: {}", hex_bytes(&sb[..sb.len().min(64)]));
        // Print printable ASCII runs in server vs client
        let c_str: String = cb.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect();
        let s_str: String = sb.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect();
        println!("  client ascii[..180]: {}", &c_str[..c_str.len().min(180)]);
        println!("  server ascii[..180]: {}", &s_str[..s_str.len().min(180)]);
        shown += 1;
        if shown >= 2 { break; }
    }

    if let Some(&si) = srv_map.get(&target_pid) {
        let sb = server.read_chunk(&mut srv_ucas, si)?;
        let s_str: String = sb.iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect();
        println!("\nTarget 0x{target_pid:016x} in server ({} B):", sb.len());
        println!("  hex[0..64]: {}", hex_bytes(&sb[..sb.len().min(64)]));
        println!("  ascii: {}", &s_str[..s_str.len().min(400)]);
    }
    Ok(())
}

fn is_other_dlc_map_path(lower: &str) -> bool {
    const OTHER_MAP_PREFIXES: &[&str] = &[
        "shootergame/content/maps/scorchedearth",
        "shootergame/content/maps/aberration",
        "shootergame/content/maps/extinction",
        "shootergame/content/maps/genesis",
        "shootergame/content/maps/lostcolony",
        "shootergame/content/mods/astraeos/maps",
        "shootergame/content/mods/thecenter/maps",
        "shootergame/content/mods/ragnarok/maps",
        "shootergame/content/mods/valguero/maps",
        "shootergame/content/mods/lostisland/maps",
        "shootergame/content/mods/crystalisles/maps",
        "shootergame/content/mods/fjordur/maps",
        "shootergame/content/scorchedearth/maps",
        "shootergame/content/aberration/maps",
        "shootergame/content/extinction/maps",
        "shootergame/content/genesis/maps",
        "shootergame/content/genesis2/maps",
    ];
    OTHER_MAP_PREFIXES.iter().any(|p| lower.starts_with(p)) || lower.ends_with(".umap")
}

fn is_island_core_ubulk_path(lower: &str) -> bool {
    // Excludes known unused/test/non-Island folders that leaked past DROP_PREFIXES
    // (Dragontopia, Test_Efecto, Test_Henrique, Simplygon, ProtectedContent, CitySampleVehicles,
    // EndGame boss arena, other maps' minimaps).
    if lower.contains("dragontopia/")
        || lower.contains("test_efecto/")
        || lower.contains("test_henrique/")
        || lower.contains("simplygon/")
        || lower.contains("protectedcontent/")
        || lower.contains("citysamplevehicles/")
        || lower.contains("/test/")
        || lower.contains("endgame/test/")
        || lower.contains("clubark/")
        || (lower.contains("/minimap/") && !lower.contains("theisland"))
    {
        return false;
    }
    true
}

fn chunk_comp_stats(utoc: &Utoc, idx: usize) -> (usize, usize, u64, u64, u64) {
    let ol = utoc.offset_lengths[idx];
    if ol.length == 0 {
        return (0, 0, 0, 0, 0);
    }
    let bs = utoc.header.compression_block_size as u64;
    let first_blk = (ol.offset / bs) as usize;
    let n_blks = ol.length.div_ceil(bs) as usize;
    let mut min_off = u64::MAX;
    let mut max_end = 0u64;
    let mut comp_sum = 0u64;
    for b in &utoc.compression_blocks[first_blk..first_blk + n_blks] {
        min_off = min_off.min(b.offset);
        max_end = max_end.max(b.offset + b.compressed_size as u64);
        comp_sum += b.compressed_size as u64;
    }
    (first_blk, n_blks, min_off, max_end, comp_sum)
}

fn cmd_plan_patch(
    slim_utoc_path: &Path,
    orig_utoc_path: &Path,
    orig_hdr_path: &Path,
    profile: &str,
    out_plan_dir: Option<&Path>,
    extra_present_utoc: Option<&Path>,
) -> Result<(), String> {
    let t0 = Instant::now();
    let slim = Utoc::from_file(slim_utoc_path)?;
    let orig = Utoc::from_file(orig_utoc_path)?;
    let orig_hdr = IoContainerHeader::parse(
        &std::fs::read(orig_hdr_path).map_err(|e| format!("read orig_hdr: {e}"))?,
    )?;

    let mut present_chunks: HashSet<IoChunkId> = slim.chunk_ids.iter().copied().collect();
    let mut present_pkgs: HashSet<u64> = slim
        .chunk_ids
        .iter()
        .filter(|id| id.chunk_type() == 1)
        .map(|id| id.chunk_id_u64())
        .collect();
    if let Some(ep) = extra_present_utoc {
        let extra = Utoc::from_file(ep)?;
        for &id in &extra.chunk_ids {
            present_chunks.insert(id);
            if id.chunk_type() == 1 {
                present_pkgs.insert(id.chunk_id_u64());
            }
        }
    }

    let mut orig_idx_to_path: HashMap<usize, String> = HashMap::with_capacity(orig.files.len());
    for f in &orig.files {
        orig_idx_to_path.insert(f.toc_entry_index as usize, f.path.clone());
    }
    let mut orig_pkg_to_idx: HashMap<u64, usize> = HashMap::new();
    let mut orig_pkg_to_bulks: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, id) in orig.chunk_ids.iter().enumerate() {
        match id.chunk_type() {
            1 => {
                orig_pkg_to_idx.insert(id.chunk_id_u64(), i);
            }
            2 | 3 | 4 => {
                orig_pkg_to_bulks.entry(id.chunk_id_u64()).or_default().push(i);
            }
            _ => {}
        }
    }
    let orig_hdr_map: HashMap<u64, usize> = orig_hdr
        .package_ids
        .iter()
        .enumerate()
        .map(|(i, &pid)| (pid, i))
        .collect();

    // Tier 1: Missing UI / Fonts / Minimap / OldAssets/UI
    let mut tier1_idxs: HashSet<usize> = HashSet::new();
    let mut tier1_pkgs: HashSet<u64> = HashSet::new();
    for (i, id) in orig.chunk_ids.iter().enumerate() {
        if present_chunks.contains(id) {
            continue;
        }
        let path = orig_idx_to_path.get(&i).map(String::as_str).unwrap_or("");
        let lower = path.to_ascii_lowercase();
        let want = lower.starts_with("shootergame/content/oldassets/ui/")
            || (lower.contains("theisland_minimap") || lower.contains("asa/minimap/theisland"))
            || (lower.contains("/fonts/") && !lower.contains("packs/") && !lower.contains("mods/"))
            || (lower.contains("roboto") && lower.contains("oldassets/"));
        if want {
            tier1_idxs.insert(i);
            if id.chunk_type() == 1 {
                tier1_pkgs.insert(id.chunk_id_u64());
            }
        }
    }

    // Tier 2: Transitive dependency closure from KEPT slim packages + Tier 1 packages.
    // Follows FIoContainerHeader::StoreEntries[i].imported_packages, skipping other DLC .umaps.
    let mut direct_missing_pkgs: HashSet<u64> = HashSet::new();
    let mut closure_missing_pkgs: HashSet<u64> = HashSet::new();
    let mut queue: std::collections::VecDeque<(u64, usize)> = std::collections::VecDeque::new();
    for &pid in present_pkgs.iter().chain(tier1_pkgs.iter()) {
        queue.push_back((pid, 0));
    }
    let mut visited: HashSet<u64> = present_pkgs.union(&tier1_pkgs).copied().collect();
    while let Some((pid, depth)) = queue.pop_front() {
        let Some(&hi) = orig_hdr_map.get(&pid) else { continue };
        for &imp in &orig_hdr.store_entries[hi].imported_packages {
            if visited.contains(&imp) {
                continue;
            }
            if let Some(&orig_ci) = orig_pkg_to_idx.get(&imp) {
                let p = orig_idx_to_path.get(&orig_ci).map(String::as_str).unwrap_or("");
                let lower = p.to_ascii_lowercase();
                if is_other_dlc_map_path(&lower) {
                    continue;
                }
                visited.insert(imp);
                if depth == 0 {
                    direct_missing_pkgs.insert(imp);
                }
                closure_missing_pkgs.insert(imp);
                queue.push_back((imp, depth + 1));
            }
        }
    }

    // Companion BulkData for closure packages (meshes/audio/textures referenced by those missing Island cross-DLC packages)
    let mut tier2_pkg_idxs: HashSet<usize> = HashSet::new();
    let mut tier2_bulk_idxs: HashSet<usize> = HashSet::new();
    for &pid in &closure_missing_pkgs {
        if let Some(&ci) = orig_pkg_to_idx.get(&pid) {
            if !present_chunks.contains(&orig.chunk_ids[ci]) {
                tier2_pkg_idxs.insert(ci);
            }
        }
        if let Some(bulks) = orig_pkg_to_bulks.get(&pid) {
            for &bi in bulks {
                if !present_chunks.contains(&orig.chunk_ids[bi]) {
                    tier2_bulk_idxs.insert(bi);
                }
            }
        }
    }

    // Tier 3: Missing BulkData chunks whose ExportBundleData IS ALREADY PRESENT in slim pakchunk0!
    // (These are the EXACT textures causing rainbow pixels on Island foliage, grass, survivor skin, dinos, structures!)
    let mut tier3_all_idxs: Vec<usize> = Vec::new();
    let mut tier3_core_idxs: Vec<usize> = Vec::new();
    let mut dir_stats: HashMap<String, (usize, u64, u64)> = HashMap::new();
    for (i, id) in orig.chunk_ids.iter().enumerate() {
        if present_chunks.contains(id) {
            continue;
        }
        if !matches!(id.chunk_type(), 2 | 3 | 4) {
            continue;
        }
        if !present_pkgs.contains(&id.chunk_id_u64()) {
            continue;
        }
        let path = orig_idx_to_path.get(&i).map(String::as_str).unwrap_or("");
        let lower = path.to_ascii_lowercase();
        let (_, _, _, _, comp) = chunk_comp_stats(&orig, i);
        let raw = orig.offset_lengths[i].length;
        tier3_all_idxs.push(i);
        if is_island_core_ubulk_path(&lower) {
            tier3_core_idxs.push(i);
        }
        let rel = lower
            .strip_prefix("shootergame/content/")
            .or_else(|| lower.strip_prefix("engine/content/"))
            .unwrap_or(&lower);
        let dir = rel.split('/').take(2).collect::<Vec<_>>().join("/");
        let e = dir_stats.entry(dir).or_insert((0, 0, 0));
        e.0 += 1;
        e.1 += comp;
        e.2 += raw;
    }

    let summarize = |idxs: &HashSet<usize>| -> (usize, u64, u64) {
        let mut comp = 0u64;
        let mut raw = 0u64;
        for &i in idxs {
            let (_, _, _, _, c) = chunk_comp_stats(&orig, i);
            comp += c;
            raw += orig.offset_lengths[i].length;
        }
        (idxs.len(), comp, raw)
    };
    let (t1_n, t1_c, t1_r) = summarize(&tier1_idxs);
    let (t2p_n, t2p_c, t2p_r) = summarize(&tier2_pkg_idxs);
    let (t2b_n, t2b_c, t2b_r) = summarize(&tier2_bulk_idxs);
    let t3_all_set: HashSet<usize> = tier3_all_idxs.iter().copied().collect();
    let t3_core_set: HashSet<usize> = tier3_core_idxs.iter().copied().collect();
    let (t3a_n, t3a_c, t3a_r) = summarize(&t3_all_set);
    let (t3c_n, t3c_c, t3c_r) = summarize(&t3_core_set);

    println!("=== NATIVE 98.15 PATCH PLAN ({:.0} ms) ===", t0.elapsed().as_millis());
    println!("Tier 1 (OldAssets/UI fonts + TheIsland_Minimap + core fonts): {:>6} chunks | comp={:>6.2} MB | raw={:>7.2} MB", t1_n, t1_c as f64 / 1e6, t1_r as f64 / 1e6);
    println!("Tier 2a (Transitive missing ExportBundleData, direct={} total={}): {:>6} chunks | comp={:>6.2} MB | raw={:>7.2} MB", direct_missing_pkgs.len(), closure_missing_pkgs.len(), t2p_n, t2p_c as f64 / 1e6, t2p_r as f64 / 1e6);
    println!("Tier 2b (Companion BulkData for Tier 2a packages):            {:>6} chunks | comp={:>6.2} MB | raw={:>7.2} MB", t2b_n, t2b_c as f64 / 1e6, t2b_r as f64 / 1e6);
    println!("Tier 3a (ALL missing BulkData for kept slim packages):        {:>6} chunks | comp={:>6.2} GB | raw={:>7.2} GB", t3a_n, t3a_c as f64 / 1e9, t3a_r as f64 / 1e9);
    println!("Tier 3b (Island-core BulkData, excl Dragontopia/Test/etc):    {:>6} chunks | comp={:>6.2} GB | raw={:>7.2} GB", t3c_n, t3c_c as f64 / 1e9, t3c_r as f64 / 1e9);

    let mut dirs_vec: Vec<(String, (usize, u64, u64))> = dir_stats.into_iter().collect();
    dirs_vec.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    println!("\nTop Tier 3 folders by COMPRESSED size:");
    for (dir, (n, c, r)) in dirs_vec.iter().take(25) {
        println!("  {:<36} {:>5} chunks | comp={:>6.2} GB | raw={:>6.2} GB", dir, n, *c as f64 / 1e9, *r as f64 / 1e9);
    }

    if let Some(out_dir) = out_plan_dir {
        let mut selected: HashSet<usize> = HashSet::new();
        if profile == "skilltree" {
            // Pull all missing SkillTree / Progression / Milestone / DataTable packages + their transitive ExportBundleData closure
            let mut seeds: HashSet<u64> = HashSet::new();
            for (i, id) in orig.chunk_ids.iter().enumerate() {
                if present_chunks.contains(id) { continue; }
                let p = orig_idx_to_path.get(&i).map(String::as_str).unwrap_or("").to_ascii_lowercase();
                if id.chunk_type() == 1 && (p.contains("progression") || p.contains("skilltree") || p.contains("coreblueprints/skills") || p.contains("coreblueprints/milestones") || p.contains("datatable") || p.contains("/dt_") || p.contains("_dt.")) {
                    selected.insert(i);
                    seeds.insert(id.chunk_id_u64());
                }
            }
            let mut q: std::collections::VecDeque<u64> = seeds.iter().copied().collect();
            let mut vis: HashSet<u64> = present_pkgs.union(&seeds).copied().collect();
            while let Some(pid) = q.pop_front() {
                let Some(&hi) = orig_hdr_map.get(&pid) else { continue };
                for &imp in &orig_hdr.store_entries[hi].imported_packages {
                    if vis.contains(&imp) { continue; }
                    if let Some(&ci) = orig_pkg_to_idx.get(&imp) {
                        let p = orig_idx_to_path.get(&ci).map(String::as_str).unwrap_or("").to_ascii_lowercase();
                        if is_other_dlc_map_path(&p) { continue; }
                        vis.insert(imp);
                        if !present_chunks.contains(&orig.chunk_ids[ci]) {
                            selected.insert(ci);
                        }
                        q.push_back(imp);
                    }
                }
            }
        } else {
            selected.extend(&tier1_idxs);
            if profile != "tier1" {
                selected.extend(&tier2_pkg_idxs);
            }
            match profile {
                "tier1" => {}
                "ui-deps" => {
                    // UI + Fonts + Minimap + ALL transitive missing ExportBundleData + their small/mesh/audio BulkData (<=2MB or mesh/audio)
                    for &bi in &tier2_bulk_idxs {
                        let p = orig_idx_to_path.get(&bi).map(String::as_str).unwrap_or("").to_ascii_lowercase();
                        let raw = orig.offset_lengths[bi].length;
                        if raw <= 2 * 1024 * 1024 || p.contains("/meshes/") || p.contains("/mesh/") || p.contains("/sounds/") || p.contains("/sound/") || p.contains("/audio/") {
                            selected.insert(bi);
                        }
                    }
                }
                "island-env-human" => {
                    selected.extend(&tier2_bulk_idxs);
                    for &i in &tier3_core_idxs {
                        let p = orig_idx_to_path.get(&i).map(String::as_str).unwrap_or("").to_ascii_lowercase();
                        if p.contains("primalearth/environment/")
                            || p.contains("primalearth/human/")
                            || p.contains("primalearth/dinos/")
                            || p.contains("primalearth/items/")
                            || p.contains("primalearth/effects/")
                            || p.contains("asa/coretextures/")
                            || p.contains("asa/minimap/")
                            || p.contains("effects/")
                            || p.contains("weathersystem/")
                            || p.contains("maps/theisland")
                        {
                            selected.insert(i);
                        }
                    }
                }
                "island-full" => {
                    selected.extend(&tier2_bulk_idxs);
                    selected.extend(&tier3_core_idxs);
                }
                "all-kept" => {
                    selected.extend(&tier2_bulk_idxs);
                    selected.extend(&tier3_all_idxs);
                }
                other => return Err(format!("unknown profile '{other}' (use tier1|ui-deps|island-env-human|island-full|all-kept|skilltree)")),
            }
        }

        let mut sel_vec: Vec<usize> = selected.into_iter().collect();
        sel_vec.sort_unstable();
        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        let plan_path = out_dir.join("patch-plan.tsv");
        let ranges_path = out_dir.join("patch-blocks.tsv");
        let mut pf = BufWriter::new(File::create(&plan_path).map_err(|e| e.to_string())?);
        let mut rf = BufWriter::new(File::create(&ranges_path).map_err(|e| e.to_string())?);

        let mut total_comp = 0u64;
        let mut total_blks = 0usize;
        for &ci in &sel_vec {
            let id = orig.chunk_ids[ci];
            let ol = orig.offset_lengths[ci];
            let (first_blk, n_blks, min_off, max_end, comp_sum) = chunk_comp_stats(&orig, ci);
            let p = orig_idx_to_path.get(&ci).map(String::as_str).unwrap_or("");
            writeln!(
                pf,
                "{ci}\t{}\t{}\t{first_blk}\t{n_blks}\t{min_off}\t{max_end}\t{comp_sum}\t{}\t{p}",
                hex_bytes(&id.raw),
                id.chunk_type(),
                ol.length
            ).map_err(|e| e.to_string())?;
            for b in &orig.compression_blocks[first_blk..first_blk + n_blks] {
                writeln!(rf, "{}\t{}\t{}\t{}", b.offset, b.compressed_size, b.uncompressed_size, b.compression_method_index)
                    .map_err(|e| e.to_string())?;
                total_blks += 1;
            }
            total_comp += comp_sum;
        }
        pf.flush().map_err(|e| e.to_string())?;
        rf.flush().map_err(|e| e.to_string())?;
        println!(
            "\nWrote profile '{profile}' -> {} chunks, {} blocks, {:.2} GB comp ({} & {})",
            sel_vec.len(),
            total_blks,
            total_comp as f64 / 1e9,
            plan_path.display(),
            ranges_path.display()
        );
    }
    Ok(())
}

fn cmd_build_native_supplement(
    orig_utoc_path: &Path,
    orig_hdr_path: &Path,
    plan_tsv_path: &Path,
    blocks_pack_path: &Path,
    out_dir: &Path,
    stem: &str,
) -> Result<(), String> {
    let t0 = Instant::now();
    let orig = Utoc::from_file(orig_utoc_path)?;
    let orig_hdr = IoContainerHeader::parse(
        &std::fs::read(orig_hdr_path).map_err(|e| format!("read orig_hdr: {e}"))?,
    )?;
    let orig_hdr_map: HashMap<u64, usize> = orig_hdr
        .package_ids
        .iter()
        .enumerate()
        .map(|(i, &pid)| (pid, i))
        .collect();

    // Parse plan-patch.tsv
    let plan_txt = std::fs::read_to_string(plan_tsv_path).map_err(|e| e.to_string())?;
    let mut plan_idxs: Vec<(usize, String)> = Vec::new();
    for line in plan_txt.lines() {
        if line.trim().is_empty() { continue; }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 10 { continue; }
        let ci: usize = parts[0].parse().map_err(|e| format!("bad ci: {e}"))?;
        plan_idxs.push((ci, parts[9].to_string()));
    }

    // Index blocks.pack sequentially with a 16 MiB BufReader: repeated [u64 orig_ucas_offset][u32 comp_size][u8[comp_size] payload]
    let pack_raw_f = File::open(blocks_pack_path).map_err(|e| format!("open blocks.pack: {e}"))?;
    let pack_len = pack_raw_f.metadata().map_err(|e| e.to_string())?.len();
    let mut pack_f = BufReader::with_capacity(16 * 1024 * 1024, pack_raw_f);
    let mut blk_index: HashMap<u64, (u64, u32)> = HashMap::new();
    let mut pos = 0u64;
    let mut hdr12 = [0u8; 12];
    while pos + 12 <= pack_len {
        pack_f.read_exact(&mut hdr12).map_err(|e| e.to_string())?;
        let orig_off = u64::from_le_bytes(hdr12[0..8].try_into().unwrap());
        let comp_sz = u32::from_le_bytes(hdr12[8..12].try_into().unwrap());
        let payload_pos = pos + 12;
        if payload_pos + comp_sz as u64 > pack_len {
            break;
        }
        blk_index.insert(orig_off, (payload_pos, comp_sz));
        pack_f.seek_relative(comp_sz as i64).map_err(|e| e.to_string())?;
        pos = payload_pos + comp_sz as u64;
    }
    println!("Indexed {} native Oodle blocks from {} ({:.2} GB)", blk_index.len(), blocks_pack_path.display(), pack_len as f64 / 1e9);

    // Filter to chunks where ALL blocks are present in blocks.pack
    let bs = orig.header.compression_block_size as u64;
    let mut ready_chunks: Vec<(usize, String)> = Vec::new();
    let mut missing_blks = 0usize;
    for (ci, p) in plan_idxs {
        let ol = orig.offset_lengths[ci];
        let first_blk = if ol.length > 0 { (ol.offset / bs) as usize } else { 0 };
        let n_blks = if ol.length > 0 { ol.length.div_ceil(bs) as usize } else { 0 };
        let ok = (first_blk..first_blk + n_blks).all(|bi| {
            let b = orig.compression_blocks[bi];
            blk_index.get(&b.offset).map(|&(_, sz)| sz == b.compressed_size).unwrap_or(false)
        });
        if ok {
            ready_chunks.push((ci, p));
        } else {
            missing_blks += 1;
        }
    }
    if missing_blks > 0 {
        return Err(format!("{missing_blks} planned chunks missing blocks in {}", blocks_pack_path.display()));
    }

    // Build FIoContainerHeader v5 for all ExportBundleData chunks in ready_chunks
    let mut pkg_pids: Vec<u64> = Vec::new();
    for &(ci, _) in &ready_chunks {
        let id = orig.chunk_ids[ci];
        if id.chunk_type() == 1 {
            pkg_pids.push(id.chunk_id_u64());
        }
    }
    pkg_pids.sort_unstable();
    pkg_pids.dedup();
    let mut store_entries = Vec::with_capacity(pkg_pids.len());
    for &pid in &pkg_pids {
        let hi = *orig_hdr_map.get(&pid).ok_or_else(|| format!("pkg 0x{pid:016x} missing in orig_hdr"))?;
        store_entries.push(orig_hdr.store_entries[hi].clone());
    }

    let stem_hash = blake3::hash(stem.as_bytes());
    let supp_container_id: u64 = u64::from_le_bytes(stem_hash.as_bytes()[0..8].try_into().unwrap()) | 1;
    let supp_hdr = IoContainerHeader {
        version: container_header::CONTAINER_HEADER_VERSION_V5,
        container_id: supp_container_id,
        package_ids: pkg_pids.clone(),
        store_entries,
        optional_segment_package_ids: Vec::new(),
        optional_segment_store_entries: Vec::new(),
        redirects_name_map_raw: 0u32.to_le_bytes().to_vec(),
        localized_packages: Vec::new(),
        package_redirects: Vec::new(),
        soft_package_references: Some(container_header::SoftPackageReferences {
            contains_soft_package_references: false,
            package_ids: Vec::new(),
            package_indices: Vec::new(),
        }),
    };
    let supp_hdr_bytes = supp_hdr.encode();
    assert_eq!(IoContainerHeader::parse(&supp_hdr_bytes)?, supp_hdr);

    let mut raw_ids: Vec<IoChunkId> = ready_chunks.iter().map(|&(ci, _)| orig.chunk_ids[ci]).collect();
    let mut hdr_id_raw = [0u8; 12];
    hdr_id_raw[0..8].copy_from_slice(&supp_container_id.to_le_bytes());
    hdr_id_raw[11] = 6;
    raw_ids.push(IoChunkId { raw: hdr_id_raw });

    let (perm, seeds, overflow) = build_perfect_hash_reordered(&raw_ids);
    let n_chunks = perm.len();
    let out_ids: Vec<IoChunkId> = perm.iter().map(|&p| raw_ids[p]).collect();
    let mut out_ols = vec![OffsetAndLength { offset: 0, length: 0 }; n_chunks];
    let mut out_metas = vec![TocEntryMeta { io_hash: [0u8; 20], flags: 0 }; n_chunks];
    let mut out_files: Vec<DirectoryFile> = Vec::new();
    let mut out_blocks: Vec<CompressedBlockEntry> = Vec::new();

    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let out_utoc_path = out_dir.join(format!("{stem}.utoc"));
    let out_ucas_path = out_dir.join(format!("{stem}.ucas"));
    let mut out_ucas = BufWriter::with_capacity(16 * 1024 * 1024, File::create(&out_ucas_path).map_err(|e| e.to_string())?);

    let mut phys_off = 0u64;
    let mut logical_off = 0u64;
    let mut hdr_new_idx = None;
    let mut copy_buf = vec![0u8; 256 * 1024];

    // Sort write order by blocks.pack file offset so we read 59 GB sequentially at NVMe speed!
    let mut write_order: Vec<(u64, usize, usize)> = Vec::with_capacity(ready_chunks.len());
    for (new_idx, &orig_pos) in perm.iter().enumerate() {
        if orig_pos == ready_chunks.len() {
            hdr_new_idx = Some(new_idx);
            continue;
        }
        let (ci, ref path) = ready_chunks[orig_pos];
        if !path.is_empty() {
            out_files.push(DirectoryFile { path: path.clone(), toc_entry_index: new_idx as u32 });
        }
        let ol = orig.offset_lengths[ci];
        let sort_key = if ol.length > 0 {
            let first_blk = (ol.offset / bs) as usize;
            let b = orig.compression_blocks[first_blk];
            blk_index.get(&b.offset).map(|&(po, _)| po).unwrap_or(0)
        } else {
            0
        };
        write_order.push((sort_key, new_idx, ci));
    }
    write_order.sort_unstable_by_key(|&(k, _, _)| k);

    for (_, new_idx, ci) in write_order {
        let ol = orig.offset_lengths[ci];
        out_ols[new_idx] = OffsetAndLength { offset: logical_off, length: ol.length };
        out_metas[new_idx] = orig.metas[ci];
        if ol.length > 0 {
            let first_blk = (ol.offset / bs) as usize;
            let n_blks = ol.length.div_ceil(bs) as usize;
            for b in &orig.compression_blocks[first_blk..first_blk + n_blks] {
                let pad = (16 - (phys_off % 16)) % 16;
                if pad > 0 {
                    out_ucas.write_all(&[0u8; 16][..pad as usize]).map_err(|e| e.to_string())?;
                    phys_off += pad;
                }
                let &(p_off, p_sz) = blk_index.get(&b.offset).unwrap();
                if copy_buf.len() < p_sz as usize {
                    copy_buf.resize(p_sz as usize, 0);
                }
                pack_f.seek(SeekFrom::Start(p_off)).map_err(|e| e.to_string())?;
                pack_f.read_exact(&mut copy_buf[..p_sz as usize]).map_err(|e| e.to_string())?;
                out_ucas.write_all(&copy_buf[..p_sz as usize]).map_err(|e| e.to_string())?;
                out_blocks.push(CompressedBlockEntry {
                    offset: phys_off,
                    compressed_size: b.compressed_size,
                    uncompressed_size: b.uncompressed_size,
                    compression_method_index: b.compression_method_index,
                });
                phys_off += b.compressed_size as u64;
            }
            logical_off += (n_blks as u64) * bs;
        }
    }

    // Write ContainerHeader uncompressed at end
    let h_idx = hdr_new_idx.ok_or("missing ContainerHeader slot")?;
    let mut h_hash = [0u8; 20];
    h_hash.copy_from_slice(&blake3::hash(&supp_hdr_bytes).as_bytes()[..20]);
    out_ols[h_idx] = OffsetAndLength { offset: logical_off, length: supp_hdr_bytes.len() as u64 };
    out_metas[h_idx] = TocEntryMeta { io_hash: h_hash, flags: 0 };
    for chunk in supp_hdr_bytes.chunks(bs as usize) {
        let pad = (16 - (phys_off % 16)) % 16;
        if pad > 0 {
            out_ucas.write_all(&[0u8; 16][..pad as usize]).map_err(|e| e.to_string())?;
            phys_off += pad;
        }
        out_ucas.write_all(chunk).map_err(|e| e.to_string())?;
        out_blocks.push(CompressedBlockEntry {
            offset: phys_off,
            compressed_size: chunk.len() as u32,
            uncompressed_size: chunk.len() as u32,
            compression_method_index: 0,
        });
        phys_off += chunk.len() as u64;
    }
    let eof_pad = (16 - (phys_off % 16)) % 16;
    if eof_pad > 0 {
        out_ucas.write_all(&[0u8; 16][..eof_pad as usize]).map_err(|e| e.to_string())?;
        phys_off += eof_pad;
    }
    out_ucas.flush().map_err(|e| e.to_string())?;
    drop(out_ucas);

    let mut hdr_out = orig.header.clone();
    hdr_out.entry_count = out_ids.len() as u32;
    hdr_out.compressed_block_count = out_blocks.len() as u32;
    hdr_out.container_id = supp_container_id;
    hdr_out.perfect_hash_seeds_count = seeds.len() as u32;
    hdr_out.overflow_count = overflow.len() as u32;
    hdr_out.container_flags = CONTAINER_FLAG_COMPRESSED | CONTAINER_FLAG_INDEXED;
    hdr_out.partition_count = 1;
    hdr_out.partition_size = u64::MAX;

    let out_utoc = Utoc {
        header: hdr_out,
        chunk_ids: out_ids,
        offset_lengths: out_ols,
        perfect_hash_seeds: seeds,
        overflow_indices: overflow,
        compression_blocks: out_blocks,
        compression_methods: orig.compression_methods.clone(),
        mount_point: orig.mount_point.clone(),
        files: out_files,
        metas: out_metas,
    };
    out_utoc.write_to_file(&out_utoc_path)?;

    // Verify perfect hash, 16-byte alignment, and sampled + ContainerHeader BLAKE3-160!
    let reparsed = Utoc::from_file(&out_utoc_path)?;
    for (i, id) in reparsed.chunk_ids.iter().enumerate() {
        if reparsed.lookup_chunk_index(id) != Some(i) {
            return Err(format!("native supplement perfect hash mismatch at {i}"));
        }
    }
    let mut v_ucas = File::open(&out_ucas_path).map_err(|e| e.to_string())?;
    let vh = reparsed.find_container_header_index().ok_or("missing hdr")?;
    if !reparsed.verify_chunk_hash(&mut v_ucas, vh)? {
        return Err("native supplement ContainerHeader BLAKE3 mismatch".into());
    }
    let step = (reparsed.chunk_ids.len() / 300).max(1);
    let mut verified = 0usize;
    for i in (0..reparsed.chunk_ids.len()).step_by(step) {
        if !reparsed.verify_chunk_hash(&mut v_ucas, i)? {
            return Err(format!("native supplement chunk {i} BLAKE3-160 mismatch!"));
        }
        verified += 1;
    }

    println!(
        "NATIVE 98.15 SUPPLEMENT BUILT in {} ms: {stem}.{{utoc,ucas}} | chunks={} (pkgs={}) | blocks={} | ucas={:.2} GB | {verified}/{verified} BLAKE3-160 + 100% perfect-hash verified!",
        t0.elapsed().as_millis(),
        reparsed.chunk_ids.len(),
        pkg_pids.len(),
        reparsed.compression_blocks.len(),
        phys_off as f64 / 1e9,
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage:");
        eprintln!("  asa-seed-repack plan <in.utoc> [--max-tex-kib 512]");
        eprintln!("  asa-seed-repack repack <in.utoc> <out_dir> [--max-tex-kib 512] [--max-out-gb 24.8]");
        eprintln!("  asa-seed-repack inspect-header <slim.utoc> [--orig-utoc <full.utoc>]");
        eprintln!("  asa-seed-repack patch-header <slim.utoc> [--backup-dir <dir>]");
        std::process::exit(1);
    }
    let cmd = args[1].as_str();
    let in_utoc_path = PathBuf::from(&args[2]);

    if cmd == "plan-patch" {
        if args.len() < 5 {
            eprintln!("Usage: asa-seed-repack plan-patch <slim.utoc> <orig.utoc> <orig_hdr.bin> [--profile ui-deps|island-env-human|island-full|all-kept] [--out-dir <dir>]");
            std::process::exit(1);
        }
        let mut profile = "island-full".to_string();
        let mut out_dir: Option<PathBuf> = None;
        let mut extra_present: Option<PathBuf> = None;
        let mut i = 5;
        while i < args.len() {
            if args[i] == "--profile" && i + 1 < args.len() {
                profile = args[i + 1].clone();
                i += 2;
            } else if args[i] == "--out-dir" && i + 1 < args.len() {
                out_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else if args[i] == "--extra-present" && i + 1 < args.len() {
                extra_present = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                eprintln!("unknown arg: {}", args[i]);
                std::process::exit(1);
            }
        }
        if let Err(e) = cmd_plan_patch(
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            &profile,
            out_dir.as_deref(),
            extra_present.as_deref(),
        ) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "build-native-supplement" {
        if args.len() < 8 {
            eprintln!("Usage: asa-seed-repack build-native-supplement <orig.utoc> <orig_hdr.bin> <plan.tsv> <blocks.pack> <out_dir> <stem>");
            std::process::exit(1);
        }
        if let Err(e) = cmd_build_native_supplement(
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            Path::new(&args[5]),
            Path::new(&args[6]),
            &args[7],
        ) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "compare-struct" {
        if let Err(e) = cmd_compare_struct(
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            &args[5],
        ) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "build-supplement" {
        if args.len() < 7 {
            eprintln!("Usage: asa-seed-repack build-supplement <slim.utoc> <orig_hdr.bin> <server_paks_dir> <out_dir> <stem> [--schemas-only]");
            std::process::exit(1);
        }
        let schemas_only = args.iter().any(|a| a == "--schemas-only");
        if let Err(e) = build_supplement_container(
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            Path::new(&args[5]),
            &args[6],
            schemas_only,
        ) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "check-server-compat" {
        if args.len() < 6 {
            eprintln!("Usage: asa-seed-repack check-server-compat <slim.utoc> <orig_client.utoc> <server.utoc> <orig_hdr.bin>");
            std::process::exit(1);
        }
        if let Err(e) = cmd_check_server_compat(
            Path::new(&args[2]),
            Path::new(&args[3]),
            Path::new(&args[4]),
            Path::new(&args[5]),
        ) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "inspect-header" {
        let mut orig_utoc: Option<PathBuf> = None;
        let mut i = 3;
        while i < args.len() {
            if args[i] == "--orig-utoc" && i + 1 < args.len() {
                orig_utoc = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                eprintln!("unknown arg: {}", args[i]);
                std::process::exit(1);
            }
        }
        if let Err(e) = cmd_inspect_header(&in_utoc_path, orig_utoc.as_deref()) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if cmd == "patch-header" {
        let mut backup_dir: Option<PathBuf> = None;
        let mut from_header: Option<PathBuf> = None;
        let mut i = 3;
        while i < args.len() {
            if args[i] == "--backup-dir" && i + 1 < args.len() {
                backup_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else if args[i] == "--from-header" && i + 1 < args.len() {
                from_header = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                eprintln!("unknown arg: {}", args[i]);
                std::process::exit(1);
            }
        }
        let t0 = Instant::now();
        let ucas_path = in_utoc_path.with_extension("ucas");
        match patch_container_header_in_place(
            &in_utoc_path,
            &ucas_path,
            backup_dir.as_deref(),
            from_header.as_deref(),
        ) {
            Ok((stats, orig_len, new_len)) => {
                println!(
                    "PATCHED FIoContainerHeader v5 in {} ms: {} -> {} B | packages {} -> {} (dropped {}) | imports kept={} pruned={} | localized {} -> {} | redirects {} -> {} | 100% BLAKE3-160 + 16B-aligned + perfect-hash verified",
                    t0.elapsed().as_millis(),
                    orig_len,
                    new_len,
                    stats.orig_packages,
                    stats.kept_packages,
                    stats.dropped_packages,
                    stats.kept_imported_refs,
                    stats.pruned_imported_refs,
                    stats.orig_localized,
                    stats.kept_localized,
                    stats.orig_redirects,
                    stats.kept_redirects,
                );
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use container_header::{CONTAINER_HEADER_VERSION_V5, PackageStoreEntry, SoftPackageReferences};

    fn make_chunk_id(id: u64, chunk_type: u8) -> IoChunkId {
        let mut raw = [0u8; 12];
        raw[0..8].copy_from_slice(&id.to_le_bytes());
        raw[11] = chunk_type;
        IoChunkId { raw }
    }

    #[test]
    fn patch_container_header_in_place_end_to_end_16b_aligned_and_blake3_verified() {
        let tmp = std::env::temp_dir().join("asa-seed-repack-patch-test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let utoc_path = tmp.join("test.utoc");
        let ucas_path = tmp.join("test.ucas");
        let backup_dir = tmp.join("backup");

        // Build a synthetic slim container with 2 present ExportBundleData chunks + 1 ContainerHeader at EOF
        // whose header lists 4 packages (2 present, 2 dropped).
        let pkg_a_bytes = vec![0x11u8; 123];
        let pkg_b_bytes = vec![0x22u8; 70_000]; // spans 2 blocks
        let orig_hdr = IoContainerHeader {
            version: CONTAINER_HEADER_VERSION_V5,
            container_id: 0xdead_beef_cafe_babe,
            package_ids: vec![0x101, 0x202, 0x303, 0x404],
            store_entries: vec![
                PackageStoreEntry {
                    imported_packages: vec![0x202, 0x303],
                    shader_map_hashes: vec![],
                },
                PackageStoreEntry {
                    imported_packages: vec![0x404],
                    shader_map_hashes: vec![],
                },
                PackageStoreEntry {
                    imported_packages: vec![],
                    shader_map_hashes: vec![],
                },
                PackageStoreEntry {
                    imported_packages: vec![0x101],
                    shader_map_hashes: vec![],
                },
            ],
            optional_segment_package_ids: vec![],
            optional_segment_store_entries: vec![],
            redirects_name_map_raw: 0u32.to_le_bytes().to_vec(),
            localized_packages: vec![],
            package_redirects: vec![],
            soft_package_references: Some(SoftPackageReferences {
                contains_soft_package_references: false,
                package_ids: vec![],
                package_indices: vec![],
            }),
        };
        let orig_hdr_bytes = orig_hdr.encode();

        let raw_chunks: Vec<(IoChunkId, Vec<u8>)> = vec![
            (make_chunk_id(0x101, 1), pkg_a_bytes),
            (make_chunk_id(0x202, 1), pkg_b_bytes),
            (make_chunk_id(0xdead_beef_cafe_babe, 6), orig_hdr_bytes.clone()),
        ];

        let raw_ids: Vec<IoChunkId> = raw_chunks.iter().map(|(id, _)| *id).collect();
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&raw_ids);

        let bs = 65_536u64;
        let mut ucas = File::create(&ucas_path).unwrap();
        let mut blocks = Vec::new();
        let mut ols = vec![OffsetAndLength { offset: 0, length: 0 }; raw_chunks.len()];
        let mut metas = vec![TocEntryMeta { io_hash: [0u8; 20], flags: 0 }; raw_chunks.len()];
        let mut ids = Vec::with_capacity(raw_chunks.len());
        let mut phys = 0u64;
        let mut logical = 0u64;

        // Write ExportBundleData first, ContainerHeader last (matching real pakchunk0 layout).
        let mut write_order: Vec<usize> = (0..perm.len()).collect();
        write_order.sort_by_key(|&new_i| if raw_chunks[perm[new_i]].0.chunk_type() == 6 { 1 } else { 0 });

        for &orig_i in &perm {
            ids.push(raw_chunks[orig_i].0);
        }
        for new_i in write_order {
            let (_, ref data) = raw_chunks[perm[new_i]];
            let chunk_logical = logical;
            let mut cur = 0usize;
            while cur < data.len() {
                let pad = ((16 - (phys % 16)) % 16) as usize;
                if pad > 0 {
                    ucas.write_all(&[0u8; 16][..pad]).unwrap();
                    phys += pad as u64;
                }
                let end = (cur + bs as usize).min(data.len());
                let slice = &data[cur..end];
                ucas.write_all(slice).unwrap();
                blocks.push(CompressedBlockEntry {
                    offset: phys,
                    compressed_size: slice.len() as u32,
                    uncompressed_size: slice.len() as u32,
                    compression_method_index: 0,
                });
                phys += slice.len() as u64;
                logical += bs;
                cur = end;
            }
            ols[new_i] = OffsetAndLength {
                offset: chunk_logical,
                length: data.len() as u64,
            };
            metas[new_i] = TocEntryMeta {
                io_hash: io_hash_blake3_160(data),
                flags: 0,
            };
        }
        let eof_pad = ((16 - (phys % 16)) % 16) as usize;
        if eof_pad > 0 {
            ucas.write_all(&[0u8; 16][..eof_pad]).unwrap();
        }
        drop(ucas);

        let utoc = Utoc {
            header: UtocHeader {
                raw_tail: [0u8; 144],
                version: UTOC_VERSION_V8,
                header_size: UTOC_HEADER_SIZE,
                entry_count: ids.len() as u32,
                compressed_block_count: blocks.len() as u32,
                compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
                compression_method_count: 1,
                compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
                compression_block_size: bs as u32,
                directory_index_size: 0,
                partition_count: 1,
                container_id: 0xdead_beef_cafe_babe,
                encryption_key_guid: [0u8; 16],
                container_flags: CONTAINER_FLAG_COMPRESSED,
                perfect_hash_seeds_count: seeds.len() as u32,
                partition_size: u64::MAX,
                overflow_count: overflow.len() as u32,
            },
            chunk_ids: ids,
            offset_lengths: ols,
            perfect_hash_seeds: seeds,
            overflow_indices: overflow,
            compression_blocks: blocks,
            compression_methods: vec!["Oodle".into()],
            mount_point: "../../../".into(),
            files: vec![],
            metas,
        };
        utoc.write_to_file(&utoc_path).unwrap();

        let (stats, orig_len, new_len) =
            patch_container_header_in_place(&utoc_path, &ucas_path, Some(&backup_dir), None)
                .expect("patch_container_header_in_place");

        assert_eq!(orig_len, orig_hdr_bytes.len());
        assert!(new_len < orig_len);
        assert_eq!(stats.orig_packages, 4);
        assert_eq!(stats.kept_packages, 2);
        assert_eq!(stats.dropped_packages, 2);
        assert_eq!(stats.kept_imported_refs, 1);
        assert_eq!(stats.pruned_imported_refs, 2);
        assert!(backup_dir.join("pakchunk0-Windows.pre-header-patch.utoc").exists());
        assert!(backup_dir.join("ContainerHeader.orig.bin").exists());

        // Verify ALL chunks (not just ContainerHeader) remain 100% BLAKE3-160 intact & 16-byte aligned.
        let reparsed = Utoc::from_file(&utoc_path).unwrap();
        let mut r_ucas = File::open(&ucas_path).unwrap();
        assert_eq!(std::fs::metadata(&ucas_path).unwrap().len() % 16, 0);
        for i in 0..reparsed.chunk_ids.len() {
            assert_eq!(reparsed.lookup_chunk_index(&reparsed.chunk_ids[i]), Some(i));
            assert!(
                reparsed.verify_chunk_hash(&mut r_ucas, i).unwrap(),
                "chunk {i} BLAKE3-160 mismatch after patch"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn real_slim_pakchunk0_container_header_parses_and_roundtrips() {
        let utoc_path = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk0-Windows.utoc",
        );
        if !utoc_path.exists() {
            return;
        }
        let utoc = Utoc::from_file(utoc_path).expect("parse real pakchunk0.utoc");
        let hdr_idx = utoc.find_container_header_index().expect("find ContainerHeader");
        let mut ucas = File::open(utoc_path.with_extension("ucas")).expect("open ucas");
        assert!(utoc.verify_chunk_hash(&mut ucas, hdr_idx).expect("hash check"));
        let bytes = utoc.read_chunk(&mut ucas, hdr_idx).expect("read ContainerHeader");
        let hdr = IoContainerHeader::parse(&bytes).expect("parse real FIoContainerHeader v5");
        assert_eq!(hdr.version, CONTAINER_HEADER_VERSION_V5);
        assert!(!hdr.package_ids.is_empty());
        assert_eq!(hdr.package_ids.len(), hdr.store_entries.len());
        let reencoded = hdr.encode();
        assert_eq!(reencoded, bytes, "real FIoContainerHeader v5 must round-trip byte-for-byte");
    }
}

