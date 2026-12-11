// pak.rs — UE 5.8.3 Pak v12 reader with Oodle Kraken extraction for inspecting shipped config INIs & metadata.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::codec::{Codec, decompress_block};

const PAK_MAGIC: u32 = 0x5a6f_12e1;

#[derive(Debug, Clone)]
pub struct PakEntry {
    pub path: String,
    pub offset: u64,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
    pub compression_method_idx: u8,
    pub compression_block_count: u32,
    pub compression_block_size: u32,
    pub encrypted: bool,
}

#[derive(Debug)]
pub struct PakArchive {
    pub version: u32,
    pub mount_point: String,
    pub compression_methods: Vec<String>,
    pub entries: Vec<PakEntry>,
}

fn read_fstring_raw(buf: &[u8], off: &mut usize) -> Result<String, String> {
    let len = i32::from_le_bytes(buf[*off..*off + 4].try_into().unwrap());
    *off += 4;
    if len == 0 {
        return Ok(String::new());
    }
    if len > 0 {
        let n = len as usize;
        let s = String::from_utf8_lossy(&buf[*off..*off + n])
            .trim_end_matches('\0')
            .to_string();
        *off += n;
        Ok(s)
    } else {
        let n = (-len) as usize * 2;
        let u16s: Vec<u16> = buf[*off..*off + n]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        *off += n;
        Ok(String::from_utf16_lossy(&u16s)
            .trim_end_matches('\0')
            .to_string())
    }
}

impl PakArchive {
    pub fn open(path: &Path) -> Result<(Self, File), String> {
        let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let size = f.metadata().map_err(|e| e.to_string())?.len();
        let tail_len = size.min(256) as usize;
        let mut tail = vec![0u8; tail_len];
        f.seek(SeekFrom::Start(size - tail_len as u64))
            .map_err(|e| e.to_string())?;
        f.read_exact(&mut tail).map_err(|e| e.to_string())?;

        let magic_pos = tail
            .windows(4)
            .position(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) == PAK_MAGIC)
            .ok_or("PAK magic not found in footer")?;
        if magic_pos < 17 {
            return Err("invalid PAK footer layout".into());
        }
        let ftr = &tail[magic_pos - 17..];
        let encrypted_idx = ftr[16] != 0;
        if encrypted_idx {
            return Err("encrypted PAK index not supported".into());
        }
        let version = u32::from_le_bytes(ftr[21..25].try_into().unwrap());
        let index_off = u64::from_le_bytes(ftr[25..33].try_into().unwrap());
        let index_size = u64::from_le_bytes(ftr[33..41].try_into().unwrap());
        let mut compression_methods = Vec::new();
        for i in 0..5 {
            let start = 61 + i * 32;
            if start + 32 > ftr.len() {
                break;
            }
            let s = String::from_utf8_lossy(&ftr[start..start + 32])
                .trim_end_matches('\0')
                .to_string();
            if !s.is_empty() {
                compression_methods.push(s);
            }
        }

        let mut idx = vec![0u8; index_size as usize];
        f.seek(SeekFrom::Start(index_off))
            .map_err(|e| e.to_string())?;
        f.read_exact(&mut idx).map_err(|e| e.to_string())?;

        let mut o = 0usize;
        let mount_point = read_fstring_raw(&idx, &mut o)?;
        let _num_entries = u32::from_le_bytes(idx[o..o + 4].try_into().unwrap());
        o += 4 + 8; // num_entries + path_hash_seed
        let has_phi = i32::from_le_bytes(idx[o..o + 4].try_into().unwrap());
        o += 4;
        if has_phi != 0 {
            o += 8 + 8 + 20;
        }
        let has_fdi = i32::from_le_bytes(idx[o..o + 4].try_into().unwrap());
        o += 4;
        if has_fdi == 0 {
            return Err("PAK has no FullDirectoryIndex".into());
        }
        let fdi_off = u64::from_le_bytes(idx[o..o + 8].try_into().unwrap());
        o += 8;
        let fdi_size = u64::from_le_bytes(idx[o..o + 8].try_into().unwrap());
        o += 8 + 20;
        let enc_size = i32::from_le_bytes(idx[o..o + 4].try_into().unwrap()) as usize;
        o += 4;
        let enc_buf = &idx[o..o + enc_size];

        let mut fdi = vec![0u8; fdi_size as usize];
        f.seek(SeekFrom::Start(fdi_off)).map_err(|e| e.to_string())?;
        f.read_exact(&mut fdi).map_err(|e| e.to_string())?;

        let mut p = 0usize;
        let dir_count = i32::from_le_bytes(fdi[p..p + 4].try_into().unwrap()) as usize;
        p += 4;
        let mut entries = Vec::new();
        for _ in 0..dir_count {
            let dname = read_fstring_raw(&fdi, &mut p)?;
            let fc = i32::from_le_bytes(fdi[p..p + 4].try_into().unwrap()) as usize;
            p += 4;
            for _ in 0..fc {
                let fname = read_fstring_raw(&fdi, &mut p)?;
                let enc_off = i32::from_le_bytes(fdi[p..p + 4].try_into().unwrap()) as usize;
                p += 4;

                let mut ep = enc_off;
                let bits = u32::from_le_bytes(enc_buf[ep..ep + 4].try_into().unwrap());
                ep += 4;
                let comp_method_idx = ((bits >> 23) & 0x3f) as u8;
                let is_offset_32 = ((bits >> 31) & 1) != 0;
                let is_uncomp_32 = ((bits >> 30) & 1) != 0;
                let is_size_32 = ((bits >> 29) & 1) != 0;
                let encrypted = ((bits >> 22) & 1) != 0;
                let comp_block_count = (bits >> 6) & 0xffff;
                let comp_block_size = (bits & 0x3f) << 11;

                let offset = if is_offset_32 {
                    let v = u32::from_le_bytes(enc_buf[ep..ep + 4].try_into().unwrap()) as u64;
                    ep += 4;
                    v
                } else {
                    let v = u64::from_le_bytes(enc_buf[ep..ep + 8].try_into().unwrap());
                    ep += 8;
                    v
                };
                let uncompressed_size = if is_uncomp_32 {
                    let v = u32::from_le_bytes(enc_buf[ep..ep + 4].try_into().unwrap()) as u64;
                    ep += 4;
                    v
                } else {
                    let v = u64::from_le_bytes(enc_buf[ep..ep + 8].try_into().unwrap());
                    ep += 8;
                    v
                };
                let compressed_size = if comp_method_idx != 0 {
                    if is_size_32 {
                        u32::from_le_bytes(enc_buf[ep..ep + 4].try_into().unwrap()) as u64
                    } else {
                        u64::from_le_bytes(enc_buf[ep..ep + 8].try_into().unwrap())
                    }
                } else {
                    uncompressed_size
                };

                entries.push(PakEntry {
                    path: format!("{dname}{fname}"),
                    offset,
                    uncompressed_size,
                    compressed_size,
                    compression_method_idx: comp_method_idx,
                    compression_block_count: comp_block_count,
                    compression_block_size: comp_block_size,
                    encrypted,
                });
            }
        }

        Ok((
            Self {
                version,
                mount_point,
                compression_methods,
                entries,
            },
            f,
        ))
    }

    pub fn read_entry(&self, f: &mut File, entry: &PakEntry) -> Result<Vec<u8>, String> {
        if entry.encrypted {
            return Err(format!("entry {} is encrypted", entry.path));
        }
        // Inline FPakEntry header immediately precedes payload at entry.offset:
        // Offset(8) + Size(8) + UncompSize(8) + CompMethod(4) + Hash(20) = 48 bytes,
        // followed by if comp_method != 0: BlockCount(4) + BlockCount * (Start(8)+End(8)),
        // followed by Flags(1) + CompressionBlockSize(4).
        f.seek(SeekFrom::Start(entry.offset))
            .map_err(|e| e.to_string())?;
        let mut hdr = [0u8; 48];
        f.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        let comp_method = u32::from_le_bytes(hdr[24..28].try_into().unwrap());

        if comp_method == 0 {
            let mut tail = [0u8; 5]; // Flags(1) + CompressionBlockSize(4)
            f.read_exact(&mut tail).map_err(|e| e.to_string())?;
            let mut out = vec![0u8; entry.uncompressed_size as usize];
            f.read_exact(&mut out).map_err(|e| e.to_string())?;
            return Ok(out);
        }

        let mut bc_buf = [0u8; 4];
        f.read_exact(&mut bc_buf).map_err(|e| e.to_string())?;
        let bc = u32::from_le_bytes(bc_buf) as usize;
        let mut blocks = Vec::with_capacity(bc);
        for _ in 0..bc {
            let mut pair = [0u8; 16];
            f.read_exact(&mut pair).map_err(|e| e.to_string())?;
            let start = u64::from_le_bytes(pair[0..8].try_into().unwrap());
            let end = u64::from_le_bytes(pair[8..16].try_into().unwrap());
            blocks.push((start, end));
        }
        let mut tail = [0u8; 5];
        f.read_exact(&mut tail).map_err(|e| e.to_string())?;
        let block_size = u32::from_le_bytes(tail[1..5].try_into().unwrap()) as usize;

        let codec_name = self
            .compression_methods
            .get((comp_method - 1) as usize)
            .ok_or_else(|| format!("unknown pak compression method {comp_method}"))?;
        let codec = Codec::from_ue_name(codec_name)?;

        let mut out = Vec::with_capacity(entry.uncompressed_size as usize);
        let mut remaining = entry.uncompressed_size as usize;
        for (start, end) in blocks {
            // In Pak v8+, block start/end are relative to entry.offset.
            f.seek(SeekFrom::Start(entry.offset + start))
                .map_err(|e| e.to_string())?;
            let clen = (end - start) as usize;
            let mut cbuf = vec![0u8; clen];
            f.read_exact(&mut cbuf).map_err(|e| e.to_string())?;
            let want = remaining.min(if block_size > 0 { block_size } else { remaining });
            let dec = decompress_block(codec, &cbuf, want)?;
            out.extend_from_slice(&dec);
            remaining -= dec.len();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_real_default_scalability_ini_from_pakchunk0() {
        let pak_path = Path::new(
            r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-WindowsServer.pak",
        );
        if !pak_path.exists() {
            return;
        }
        let (pak, mut f) = PakArchive::open(pak_path).expect("open real pakchunk0.pak");
        assert_eq!(pak.version, 12);
        assert_eq!(pak.compression_methods, vec!["Oodle"]);
        let entry = pak
            .entries
            .iter()
            .find(|e| e.path.ends_with("ShooterGame/Config/DefaultScalability.ini"))
            .expect("DefaultScalability.ini present");
        let bytes = pak
            .read_entry(&mut f, entry)
            .expect("Oodle-decode DefaultScalability.ini");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains('[') && bytes.len() == entry.uncompressed_size as usize,
            "unexpected INI content"
        );
    }
}
