// utoc.rs — Full UE 5.8.3 IoStore v8 (.utoc/.ucas) parser, verifier, chunk reader, perfect-hash generator, and writer.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::codec::{Codec, decompress_block, io_hash_blake3_160};

pub const UTOC_MAGIC: [u8; 16] = *b"-==--==--==--==-";
pub const UTOC_HEADER_SIZE: u32 = 144;
pub const UTOC_VERSION_V8: u8 = 8; // EIoStoreTocVersion::ReplaceIoChunkHashWithIoHash
pub const COMPRESSED_BLOCK_ENTRY_SIZE: u32 = 12;
pub const COMPRESSION_METHOD_NAME_LEN: u32 = 32;
pub const DEFAULT_COMPRESSION_BLOCK_SIZE: u32 = 65_536;

pub const CONTAINER_FLAG_COMPRESSED: u8 = 1 << 0;
pub const CONTAINER_FLAG_ENCRYPTED: u8 = 1 << 1;
pub const CONTAINER_FLAG_SIGNED: u8 = 1 << 2;
pub const CONTAINER_FLAG_INDEXED: u8 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChunkType {
    Invalid,
    ExportBundleData,
    BulkData,
    OptionalBulkData,
    MemoryMappedBulkData,
    ScriptObjects,
    ContainerHeader,
    ExternalFile,
    ShaderCodeLibrary,
    ShaderCode,
    PackageStoreEntry,
    DerivedData,
    EditorDerivedData,
    PackageResource,
    Unknown(u8),
}

impl ChunkType {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Invalid,
            1 => Self::ExportBundleData,
            2 => Self::BulkData,
            3 => Self::OptionalBulkData,
            4 => Self::MemoryMappedBulkData,
            5 => Self::ScriptObjects,
            6 => Self::ContainerHeader,
            7 => Self::ExternalFile,
            8 => Self::ShaderCodeLibrary,
            9 => Self::ShaderCode,
            10 => Self::PackageStoreEntry,
            11 => Self::DerivedData,
            12 => Self::EditorDerivedData,
            13 => Self::PackageResource,
            other => Self::Unknown(other),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Invalid => "Invalid",
            Self::ExportBundleData => "ExportBundleData",
            Self::BulkData => "BulkData",
            Self::OptionalBulkData => "OptionalBulkData",
            Self::MemoryMappedBulkData => "MemoryMappedBulkData",
            Self::ScriptObjects => "ScriptObjects",
            Self::ContainerHeader => "ContainerHeader",
            Self::ExternalFile => "ExternalFile",
            Self::ShaderCodeLibrary => "ShaderCodeLibrary",
            Self::ShaderCode => "ShaderCode",
            Self::PackageStoreEntry => "PackageStoreEntry",
            Self::DerivedData => "DerivedData",
            Self::EditorDerivedData => "EditorDerivedData",
            Self::PackageResource => "PackageResource",
            Self::Unknown(_) => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IoChunkId {
    pub raw: [u8; 12],
}

impl IoChunkId {
    pub fn chunk_id(&self) -> u64 {
        u64::from_le_bytes(self.raw[0..8].try_into().unwrap())
    }
    pub fn chunk_index(&self) -> u16 {
        u16::from_le_bytes(self.raw[8..10].try_into().unwrap())
    }
    pub fn chunk_type_raw(&self) -> u8 {
        self.raw[11]
    }
    pub fn chunk_type(&self) -> ChunkType {
        ChunkType::from_u8(self.raw[11])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetAndLength {
    pub offset: u64,
    pub length: u64,
}

impl OffsetAndLength {
    pub fn decode(b: &[u8]) -> Self {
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

    pub fn encode(self) -> [u8; 10] {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedBlockEntry {
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub compression_method_index: u8,
}

impl CompressedBlockEntry {
    pub fn decode(b: &[u8]) -> Self {
        let offset = (b[0] as u64)
            | ((b[1] as u64) << 8)
            | ((b[2] as u64) << 16)
            | ((b[3] as u64) << 24)
            | ((b[4] as u64) << 32);
        let compressed_size = (b[5] as u32) | ((b[6] as u32) << 8) | ((b[7] as u32) << 16);
        let uncompressed_size = (b[8] as u32) | ((b[9] as u32) << 8) | ((b[10] as u32) << 16);
        let compression_method_index = b[11];
        Self {
            offset,
            compressed_size,
            uncompressed_size,
            compression_method_index,
        }
    }

    pub fn encode(self) -> [u8; 12] {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TocEntryMeta {
    pub io_hash: [u8; 20],
    pub flags: u8,
}

#[derive(Debug, Clone)]
pub struct UtocHeader {
    pub version: u8,
    pub header_size: u32,
    pub entry_count: u32,
    pub compressed_block_count: u32,
    pub compressed_block_entry_size: u32,
    pub compression_method_count: u32,
    pub compression_method_name_len: u32,
    pub compression_block_size: u32,
    pub directory_index_size: u32,
    pub partition_count: u32,
    pub container_id: u64,
    pub encryption_key_guid: [u8; 16],
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub overflow_count: u32,
}

impl UtocHeader {
    pub fn is_compressed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_COMPRESSED) != 0
    }
    pub fn is_encrypted(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_ENCRYPTED) != 0
    }
    pub fn is_signed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_SIGNED) != 0
    }
    pub fn is_indexed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_INDEXED) != 0
    }

    pub fn parse(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < UTOC_HEADER_SIZE as usize {
            return Err(format!("utoc too small: {} bytes", buf.len()));
        }
        if buf[0..16] != UTOC_MAGIC {
            return Err("invalid utoc magic".into());
        }
        let version = buf[0x10];
        let header_size = u32::from_le_bytes(buf[0x14..0x18].try_into().unwrap());
        if header_size != UTOC_HEADER_SIZE {
            return Err(format!("unexpected header size {header_size}"));
        }
        let mut encryption_key_guid = [0u8; 16];
        encryption_key_guid.copy_from_slice(&buf[0x40..0x50]);
        Ok(Self {
            version,
            header_size,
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

    pub fn encode(&self) -> [u8; 144] {
        let mut b = [0u8; 144];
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
pub struct DirectoryFile {
    pub path: String,
    pub toc_entry_index: u32,
}

#[derive(Debug, Clone)]
pub struct Utoc {
    pub header: UtocHeader,
    pub chunk_ids: Vec<IoChunkId>,
    pub offset_lengths: Vec<OffsetAndLength>,
    pub perfect_hash_seeds: Vec<i32>,
    pub overflow_indices: Vec<u32>,
    pub compression_blocks: Vec<CompressedBlockEntry>,
    pub compression_methods: Vec<String>,
    pub mount_point: String,
    pub files: Vec<DirectoryFile>,
    pub metas: Vec<TocEntryMeta>,
}

/// Exact UE 5.8.3 `FIoStoreTocResource::HashChunkIdWithSeed` (verified 1152/1152 against pakchunk11-WindowsServer.utoc).
pub fn hash_chunk_id_with_seed(id: &IoChunkId, seed: i32) -> u64 {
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

/// Build UE5 perfect hash table (`PerfectHashSeeds` + `OverflowIndices`) for a set of chunk IDs.
pub fn build_perfect_hash(chunk_ids: &[IoChunkId]) -> (Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let seed_count = (n / 2).max(1);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
    for (idx, id) in chunk_ids.iter().enumerate() {
        let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
        buckets[b].push(idx);
    }
    // Sort bucket indices descending by bucket size for greedy placement.
    let mut order: Vec<usize> = (0..seed_count).collect();
    order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

    let mut seeds = vec![0i32; seed_count];
    let mut used = vec![false; n];
    let mut overflow = Vec::new();
    let mut tmp_slots = Vec::new();

    for b_idx in order {
        let bucket = &buckets[b_idx];
        if bucket.is_empty() {
            continue;
        }
        if bucket.len() == 1 {
            let chunk_i = bucket[0];
            // Single-entry bucket uses negative seed = -(index + 1).
            seeds[b_idx] = -((chunk_i as i32) + 1);
            used[chunk_i] = true;
            continue;
        }
        // Multi-entry bucket: find positive seed that places every entry at its own exact index?
        // Wait: in UE5, slots map to the chunk's own array index `chunk_i` ONLY if we reorder chunks!
        // Because we keep chunk order arbitrary here, we check if we can place or put into overflow.
        // Better: reorder chunks into perfect hash order! See `build_perfect_hash_and_order`.
        let mut found = false;
        for seed in 1i32..=256 {
            tmp_slots.clear();
            let mut ok = true;
            for &ci in bucket {
                let s = (hash_chunk_id_with_seed(&chunk_ids[ci], seed) % (n as u64)) as usize;
                if s != ci {
                    ok = false;
                    break;
                }
                tmp_slots.push(s);
            }
            if ok {
                seeds[b_idx] = seed;
                found = true;
                break;
            }
        }
        if !found {
            seeds[b_idx] = 0;
            for &ci in bucket {
                overflow.push(ci as u32);
            }
        }
    }
    (seeds, overflow)
}

/// Build UE5 perfect hash map AND return the permutation of chunk indices so 100% of lookups are O(1) with ~0 overflow!
pub fn build_perfect_hash_reordered(chunk_ids: &[IoChunkId]) -> (Vec<usize>, Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    if n == 0 {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let seed_count = (n / 2).max(1);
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
        for seed in 1i32..=10_000 {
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

    // Place all single-entry buckets and overflow entries into remaining free slots.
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
        let byte_len = len as usize;
        if *off + byte_len > buf.len() {
            return Err("EOF reading UTF-8 FString".into());
        }
        let s = String::from_utf8_lossy(&buf[*off..*off + byte_len])
            .trim_end_matches('\0')
            .to_string();
        *off += byte_len;
        Ok(s)
    } else {
        let chars = (-len) as usize;
        let byte_len = chars * 2;
        if *off + byte_len > buf.len() {
            return Err("EOF reading UTF-16 FString".into());
        }
        let u16s: Vec<u16> = buf[*off..*off + byte_len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        *off += byte_len;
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
    let len = (bytes.len() + 1) as i32;
    out.extend_from_slice(&len.to_le_bytes());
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

/// Serialize a valid UE5 IoStore DirectoryIndex tree from a flat list of `(path, toc_entry_index)`.
pub fn encode_directory_index(mount_point: &str, files: &[DirectoryFile]) -> Vec<u8> {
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
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let buf = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse(&buf)
    }

    pub fn parse(buf: &[u8]) -> Result<Self, String> {
        let header = UtocHeader::parse(buf)?;
        if header.is_encrypted() {
            return Err("encrypted utoc not supported without AES key".into());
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

        // Skip optional signature block if Signed flag set (ASA is unsigned, flags=0x09).
        if header.is_signed() {
            let hash_size = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
            off += 4 + hash_size * 2 + b_count * 20;
        }

        let dir_size = header.directory_index_size as usize;
        let (mount_point, files) = if dir_size > 0 {
            let res = parse_directory_index(&buf[off..off + dir_size])?;
            off += dir_size;
            res
        } else {
            (String::new(), Vec::new())
        };

        // Entry metas: v8 uses 24 bytes (20-byte FIoHash + 1 byte flags + 3 bytes padding).
        let mut metas = Vec::with_capacity(n);
        let remaining = buf.len().saturating_sub(off);
        if remaining >= n * 24 && header.version >= UTOC_VERSION_V8 {
            for _ in 0..n {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&buf[off..off + 20]);
                let flags = buf[off + 20];
                metas.push(TocEntryMeta { io_hash, flags });
                off += 24;
            }
        } else if remaining >= n * 33 {
            for _ in 0..n {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&buf[off..off + 20]);
                let flags = buf[off + 32];
                metas.push(TocEntryMeta { io_hash, flags });
                off += 33;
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

    pub fn lookup_chunk_index(&self, id: &IoChunkId) -> Option<usize> {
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
                if slot < self.chunk_ids.len() && self.chunk_ids[slot] == *id {
                    return Some(slot);
                }
            }
        }
        for &ov in &self.overflow_indices {
            if self.chunk_ids[ov as usize] == *id {
                return Some(ov as usize);
            }
        }
        None
    }

    pub fn codec_for_method_idx(&self, idx: u8) -> Result<Codec, String> {
        if idx == 0 {
            return Ok(Codec::None);
        }
        let name = self
            .compression_methods
            .get((idx - 1) as usize)
            .ok_or_else(|| format!("invalid compression method idx {idx}"))?;
        Codec::from_ue_name(name)
    }

    /// Read and decompress a single chunk from the paired `.ucas` file.
    pub fn read_chunk(&self, ucas: &mut File, entry_idx: usize) -> Result<Vec<u8>, String> {
        let ol = self
            .offset_lengths
            .get(entry_idx)
            .ok_or_else(|| format!("entry_idx {entry_idx} out of range"))?;
        let block_size = self.header.compression_block_size as u64;
        let first_block = (ol.offset / block_size) as usize;
        let last_block = if ol.length == 0 {
            first_block
        } else {
            ((ol.offset + ol.length - 1) / block_size) as usize
        };
        let mut out = Vec::with_capacity(ol.length as usize);
        let mut offset_in_first = (ol.offset % block_size) as usize;
        let mut remaining = ol.length as usize;
        let mut raw_buf = Vec::new();

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = self
                .compression_blocks
                .get(bi)
                .ok_or_else(|| format!("block {bi} out of range"))?;
            let codec = self.codec_for_method_idx(blk.compression_method_index)?;
            raw_buf.resize(blk.compressed_size as usize, 0);
            ucas.seek(SeekFrom::Start(blk.offset))
                .map_err(|e| format!("seek ucas {}: {e}", blk.offset))?;
            ucas.read_exact(&mut raw_buf)
                .map_err(|e| format!("read ucas block {bi}: {e}"))?;
            let decoded = decompress_block(codec, &raw_buf, blk.uncompressed_size as usize)?;
            let take = remaining.min(decoded.len().saturating_sub(offset_in_first));
            out.extend_from_slice(&decoded[offset_in_first..offset_in_first + take]);
            remaining -= take;
            offset_in_first = 0;
        }
        Ok(out)
    }

    /// Verify a chunk's decompressed bytes against its stored v8 `FIoHash` (BLAKE3-160).
    pub fn verify_chunk_hash(&self, ucas: &mut File, entry_idx: usize) -> Result<bool, String> {
        let data = self.read_chunk(ucas, entry_idx)?;
        let computed = io_hash_blake3_160(&data);
        let stored = self
            .metas
            .get(entry_idx)
            .ok_or("no entry meta")?
            .io_hash;
        Ok(computed == stored)
    }

    /// Encode this `Utoc` back into a valid UE 5.8.3 v8 `.utoc` binary buffer.
    pub fn encode(&self) -> Vec<u8> {
        let dir_bytes = encode_directory_index(&self.mount_point, &self.files);
        let mut hdr = self.header.clone();
        hdr.version = UTOC_VERSION_V8;
        hdr.header_size = UTOC_HEADER_SIZE;
        hdr.entry_count = self.chunk_ids.len() as u32;
        hdr.compressed_block_count = self.compression_blocks.len() as u32;
        hdr.compressed_block_entry_size = COMPRESSED_BLOCK_ENTRY_SIZE;
        hdr.compression_method_count = self.compression_methods.len() as u32;
        hdr.compression_method_name_len = COMPRESSION_METHOD_NAME_LEN;
        hdr.directory_index_size = dir_bytes.len() as u32;
        hdr.perfect_hash_seeds_count = self.perfect_hash_seeds.len() as u32;
        hdr.overflow_count = self.overflow_indices.len() as u32;
        if !dir_bytes.is_empty() {
            hdr.container_flags |= CONTAINER_FLAG_INDEXED;
        }
        if !self.compression_methods.is_empty() {
            hdr.container_flags |= CONTAINER_FLAG_COMPRESSED;
        } else {
            hdr.container_flags &= !CONTAINER_FLAG_COMPRESSED;
        }
        hdr.container_flags &= !(CONTAINER_FLAG_ENCRYPTED | CONTAINER_FLAG_SIGNED);

        let mut out = Vec::new();
        out.extend_from_slice(&hdr.encode());
        for id in &self.chunk_ids {
            out.extend_from_slice(&id.raw);
        }
        for ol in &self.offset_lengths {
            out.extend_from_slice(&ol.encode());
        }
        for &s in &self.perfect_hash_seeds {
            out.extend_from_slice(&s.to_le_bytes());
        }
        for &ov in &self.overflow_indices {
            out.extend_from_slice(&ov.to_le_bytes());
        }
        for blk in &self.compression_blocks {
            out.extend_from_slice(&blk.encode());
        }
        for m in &self.compression_methods {
            let mut slot = [0u8; 32];
            let b = m.as_bytes();
            let n = b.len().min(31);
            slot[..n].copy_from_slice(&b[..n]);
            out.extend_from_slice(&slot);
        }
        out.extend_from_slice(&dir_bytes);
        for meta in &self.metas {
            out.extend_from_slice(&meta.io_hash);
            out.push(meta.flags);
            out.extend_from_slice(&[0u8; 3]);
        }
        out
    }

    pub fn write_to_file(&self, path: &Path) -> Result<(), String> {
        let bytes = self.encode();
        let mut f = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        f.write_all(&bytes)
            .map_err(|e| format!("write {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfect_hash_reordered_resolves_100_percent() {
        let ids: Vec<IoChunkId> = (0u64..500)
            .map(|i| {
                let mut raw = [0u8; 12];
                raw[0..8].copy_from_slice(&(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).to_le_bytes());
                raw[11] = 1;
                IoChunkId { raw }
            })
            .collect();
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&ids);
        let reordered: Vec<IoChunkId> = perm.iter().map(|&i| ids[i]).collect();
        let utoc = Utoc {
            header: UtocHeader {
                version: UTOC_VERSION_V8,
                header_size: UTOC_HEADER_SIZE,
                entry_count: reordered.len() as u32,
                compressed_block_count: 0,
                compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
                compression_method_count: 0,
                compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
                compression_block_size: DEFAULT_COMPRESSION_BLOCK_SIZE,
                directory_index_size: 0,
                partition_count: 1,
                container_id: 42,
                encryption_key_guid: [0u8; 16],
                container_flags: 0,
                perfect_hash_seeds_count: seeds.len() as u32,
                partition_size: u64::MAX,
                overflow_count: overflow.len() as u32,
            },
            chunk_ids: reordered.clone(),
            offset_lengths: vec![OffsetAndLength { offset: 0, length: 0 }; reordered.len()],
            perfect_hash_seeds: seeds,
            overflow_indices: overflow,
            compression_blocks: Vec::new(),
            compression_methods: Vec::new(),
            mount_point: "../../../".into(),
            files: Vec::new(),
            metas: vec![
                TocEntryMeta {
                    io_hash: [0u8; 20],
                    flags: 0
                };
                reordered.len()
            ],
        };
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(utoc.lookup_chunk_index(id), Some(idx));
        }
        // Round-trip binary encode -> parse
        let encoded = utoc.encode();
        let parsed = Utoc::parse(&encoded).expect("parse encoded utoc");
        assert_eq!(parsed.chunk_ids.len(), 500);
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(parsed.lookup_chunk_index(id), Some(idx));
        }
    }

    #[test]
    fn real_ue583_pakchunk11_verify_hashes_and_perfect_hash() {
        let utoc_path = Path::new(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.utoc",
        );
        let ucas_path = Path::new(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.ucas",
        );
        if !utoc_path.exists() {
            return; // skip cleanly if local ASA server not present
        }
        let utoc = Utoc::from_file(utoc_path).expect("parse real pakchunk11 utoc");
        assert_eq!(utoc.header.version, 8);
        assert!(!utoc.header.is_encrypted());
        assert!(!utoc.header.is_signed());
        assert!(utoc.header.is_compressed());
        assert_eq!(utoc.compression_methods, vec!["Oodle"]);
        assert_eq!(utoc.chunk_ids.len(), 1152);
        // Verify 100% perfect hash lookup
        for (i, id) in utoc.chunk_ids.iter().enumerate() {
            assert_eq!(utoc.lookup_chunk_index(id), Some(i));
        }
        // Verify real Oodle Kraken decompression + BLAKE3-160 FIoHash match across first 50 chunks!
        let mut ucas = File::open(ucas_path).expect("open real pakchunk11 ucas");
        for i in 0..50 {
            let ok = utoc
                .verify_chunk_hash(&mut ucas, i)
                .expect("decompress & hash real Oodle Kraken chunk");
            assert!(ok, "BLAKE3-160 FIoHash mismatch on real chunk {i}");
        }
    }
}
