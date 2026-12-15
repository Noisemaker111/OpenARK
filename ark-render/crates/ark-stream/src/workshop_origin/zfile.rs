//! Random-access reader for ARK Workshop `.z` chunked-zlib files (Stage 114.1).
//!
//! Layout (matching `ark-render/src/modsync/unpack.rs` and `panel/src/modinstall.rs`):
//! - `[0..8)`   u64 LE `Z_SIGNATURE = 0x9E2A83C1`
//! - `[8..16)`  u64 LE `block_size` (typically 131072 = 128 KiB)
//! - `[16..24)` u64 LE `total_comp`
//! - `[24..32)` u64 LE `total_uncomp`
//! - `[32..32 + 16*N)` pairs of `(comp_len: u64 LE, uncomp_len: u64 LE)` until `sum(uncomp_len) == total_uncomp`
//! - `[header_end..)` concatenated RFC 1950 zlib streams of length `comp_len[i]`.

use std::io;

pub const Z_SIGNATURE: u64 = 0x9E2A_83C1;
/// Initial header prefix read to parse almost every `.z` file in one chunk-0 fetch.
pub const Z_INITIAL_PROBE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZBlock {
    pub comp_offset: u64,
    pub comp_len: u32,
    pub uncomp_offset: u64,
    pub uncomp_len: u32,
}

impl ZBlock {
    #[inline]
    pub fn uncomp_end(&self) -> u64 {
        self.uncomp_offset + self.uncomp_len as u64
    }

    #[inline]
    pub fn comp_end(&self) -> u64 {
        self.comp_offset + self.comp_len as u64
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZIndex {
    pub total_uncomp: u64,
    pub blocks: Vec<ZBlock>,
}

impl ZIndex {
    /// Blocks overlapping `[offset, offset + len)` by binary search.
    pub fn blocks_for_range(&self, offset: u64, len: u64) -> &[ZBlock] {
        if len == 0 || self.blocks.is_empty() {
            return &[];
        }
        let end = offset.saturating_add(len);
        let first = self.blocks.partition_point(|b| b.uncomp_end() <= offset);
        let last = self.blocks.partition_point(|b| b.uncomp_offset < end);
        if first >= last { &[] } else { &self.blocks[first..last] }
    }
}

pub enum HeaderParse {
    Complete(ZIndex),
    /// Header table extends beyond the bytes supplied so far; caller should fetch at least this many bytes.
    NeedMore(u64),
}

fn u64_le(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    Some(u64::from_le_bytes(s.try_into().unwrap()))
}

/// Parses the `.z` header table from a prefix of the `.z` file of total size `z_file_size`.
pub fn parse_z_header(prefix: &[u8], z_file_size: u64, label: &str) -> io::Result<HeaderParse> {
    if prefix.len() < 32 {
        if z_file_size < 32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{label}: truncated .z header ({z_file_size} B)"),
            ));
        }
        return Ok(HeaderParse::NeedMore(32));
    }
    let sig = u64_le(prefix, 0).unwrap();
    if sig != Z_SIGNATURE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label}: bad .z signature {sig:#x}"),
        ));
    }
    let block_size = u64_le(prefix, 8).unwrap();
    let total_uncomp = u64_le(prefix, 24).unwrap();
    if total_uncomp == 0 {
        return Ok(HeaderParse::Complete(ZIndex {
            total_uncomp: 0,
            blocks: Vec::new(),
        }));
    }

    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut at = 32usize;
    let mut uncomp_sum = 0u64;
    while uncomp_sum < total_uncomp {
        if at + 16 > prefix.len() {
            if (at as u64) + 16 > z_file_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{label}: .z block table truncated at {at} B"),
                ));
            }
            // Estimate exact table size from block_size if plausible, else double.
            let est_blocks = if block_size > 0 {
                total_uncomp.div_ceil(block_size).saturating_add(4)
            } else {
                (pairs.len() as u64).saturating_mul(2).max(256)
            };
            let need = 32u64
                .saturating_add(est_blocks.saturating_mul(16))
                .max((at as u64).saturating_add(64 * 1024))
                .min(z_file_size);
            return Ok(HeaderParse::NeedMore(need));
        }
        let comp = u64_le(prefix, at).unwrap();
        let uncomp = u64_le(prefix, at + 8).unwrap();
        if uncomp == 0 || comp > u32::MAX as u64 || uncomp > u32::MAX as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{label}: invalid .z block entry ({comp}, {uncomp})"),
            ));
        }
        pairs.push((comp as u32, uncomp as u32));
        uncomp_sum = uncomp_sum.saturating_add(uncomp);
        at += 16;
    }
    if uncomp_sum != total_uncomp {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label}: .z block sum {uncomp_sum} != header {total_uncomp}"),
        ));
    }

    let mut comp_off = at as u64;
    let mut uncomp_off = 0u64;
    let mut blocks = Vec::with_capacity(pairs.len());
    for (comp_len, uncomp_len) in pairs {
        let comp_end = comp_off.saturating_add(comp_len as u64);
        if comp_end > z_file_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{label}: .z compressed block [{comp_off}, {comp_end}) past EOF {z_file_size}"),
            ));
        }
        blocks.push(ZBlock {
            comp_offset: comp_off,
            comp_len,
            uncomp_offset: uncomp_off,
            uncomp_len,
        });
        comp_off = comp_end;
        uncomp_off += uncomp_len as u64;
    }
    Ok(HeaderParse::Complete(ZIndex { total_uncomp, blocks }))
}

/// Encodes raw bytes into an ARK `.z` chunked-zlib container (for tests).
#[cfg(test)]
pub fn encode_z(raw: &[u8], block_size: usize) -> Vec<u8> {
    let bs = block_size.max(1);
    let mut comp_blocks: Vec<(Vec<u8>, usize)> = Vec::new();
    for chunk in raw.chunks(bs) {
        let c = steam_content::deflate_zlib(chunk);
        comp_blocks.push((c, chunk.len()));
    }
    let total_comp: u64 = comp_blocks.iter().map(|(c, _)| c.len() as u64).sum();
    let mut out = Vec::with_capacity(32 + comp_blocks.len() * 16 + total_comp as usize);
    out.extend_from_slice(&Z_SIGNATURE.to_le_bytes());
    out.extend_from_slice(&(bs as u64).to_le_bytes());
    out.extend_from_slice(&total_comp.to_le_bytes());
    out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    for (c, u) in &comp_blocks {
        out.extend_from_slice(&(c.len() as u64).to_le_bytes());
        out.extend_from_slice(&(*u as u64).to_le_bytes());
    }
    for (c, _) in comp_blocks {
        out.extend_from_slice(&c);
    }
    out
}
