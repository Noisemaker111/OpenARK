// pak.rs — UE 5.8.3 Pak v12 reader with Oodle Kraken extraction for `asatool lint stream`,
// `asatool lint cvar`, and `asatool atlas` (`WindowsEngine.ini`, `BaseScalability.ini`,
// `DefaultEngine.ini`, `GlobalShaderCache`, fonts, and `AssetRegistry.bin`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const PAK_MAGIC: u32 = 0x5A6F_12E1;

#[derive(Debug, Clone)]
pub struct PakEntry {
    pub path: String,
    pub offset: u64,
    pub uncompressed_size: u64,
    pub encrypted: bool,
}

#[derive(Debug)]
pub struct PakArchive {
    pub compression_methods: Vec<String>,
    pub entries: Vec<PakEntry>,
}

fn read_fstring_raw(buf: &[u8], off: &mut usize) -> Result<String, String> {
    if *off + 4 > buf.len() {
        return Err("EOF reading Pak FString len".into());
    }
    let len = i32::from_le_bytes(buf[*off..*off + 4].try_into().unwrap());
    *off += 4;
    if len == 0 {
        return Ok(String::new());
    }
    if len > 0 {
        let n = len as usize;
        if *off + n > buf.len() {
            return Err("EOF reading Pak ASCII FString".into());
        }
        let s = String::from_utf8_lossy(&buf[*off..*off + n])
            .trim_end_matches('\0')
            .to_string();
        *off += n;
        Ok(s)
    } else {
        let n = (-len) as usize * 2;
        if *off + n > buf.len() {
            return Err("EOF reading Pak UTF-16 FString".into());
        }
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
        if ftr[16] != 0 {
            return Err("encrypted PAK index not supported".into());
        }
        let _version = u32::from_le_bytes(ftr[21..25].try_into().unwrap());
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
        let _mount_point = read_fstring_raw(&idx, &mut o)?;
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
                let comp_method_idx = ((bits >> 23) & 0x3F) as u8;
                let is_offset_32 = ((bits >> 31) & 1) != 0;
                let is_uncomp_32 = ((bits >> 30) & 1) != 0;
                let is_size_32 = ((bits >> 29) & 1) != 0;
                let encrypted = ((bits >> 22) & 1) != 0;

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
                let _compressed_size = if comp_method_idx != 0 {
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
                    encrypted,
                });
            }
        }

        Ok((
            Self {
                compression_methods,
                entries,
            },
            f,
        ))
    }

    pub fn find_by_suffix(&self, suffix: &str) -> Option<&PakEntry> {
        let suf_lower = suffix.replace('\\', "/").to_ascii_lowercase();
        self.entries
            .iter()
            .find(|e| e.path.replace('\\', "/").to_ascii_lowercase().ends_with(&suf_lower))
    }

    pub fn read_entry(&self, f: &mut File, entry: &PakEntry) -> Result<Vec<u8>, String> {
        if entry.encrypted {
            return Err(format!("entry {} is encrypted", entry.path));
        }
        f.seek(SeekFrom::Start(entry.offset))
            .map_err(|e| e.to_string())?;
        let mut hdr = [0u8; 48];
        f.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        let comp_method = u32::from_le_bytes(hdr[24..28].try_into().unwrap());

        if comp_method == 0 {
            let mut tail = [0u8; 5];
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

        let mut out = Vec::with_capacity(entry.uncompressed_size as usize);
        let mut remaining = entry.uncompressed_size as usize;
        let mut extractor = oozextract::Extractor::new();
        for (start, end) in blocks {
            f.seek(SeekFrom::Start(entry.offset + start))
                .map_err(|e| e.to_string())?;
            let clen = (end - start) as usize;
            let mut cbuf = vec![0u8; clen];
            f.read_exact(&mut cbuf).map_err(|e| e.to_string())?;
            let want = remaining.min(if block_size > 0 { block_size } else { remaining });
            if codec_name.eq_ignore_ascii_case("oodle") {
                let mut dec = vec![0u8; want];
                let written = extractor
                    .read_from_slice(&cbuf, &mut dec)
                    .map_err(|e| format!("oodle decompress {}: {e:?}", entry.path))?;
                if written != want {
                    return Err(format!(
                        "oodle decoded {written} bytes, expected {want} for {}",
                        entry.path
                    ));
                }
                out.extend_from_slice(&dec);
                remaining -= written;
            } else {
                return Err(format!(
                    "unsupported pak codec '{codec_name}' for {}",
                    entry.path
                ));
            }
        }
        Ok(out)
    }

    pub fn read_text_by_suffix(&self, f: &mut File, suffix: &str) -> Result<Option<String>, String> {
        let Some(ent) = self.find_by_suffix(suffix) else {
            return Ok(None);
        };
        if ent.uncompressed_size == 0 {
            return Ok(Some(String::new()));
        }
        let bytes = self.read_entry(f, ent)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Mounted DLC map descriptor parsed from `ShooterGame/Config/Windows/WindowsEngine.ini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedDlcMap {
    pub name: String,
    pub map: String,
    pub content_path: String,
    pub steam_id: String,
}

/// Parse `+MountedDLCs=(Name="...", Map="...", Path="...", ID="...")` entries from `WindowsEngine.ini`.
pub fn parse_mounted_dlcs(ini_text: &str) -> Vec<MountedDlcMap> {
    let mut out = Vec::new();
    for raw in ini_text.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("+MountedDLCs=(") else {
            continue;
        };
        let body = rest.trim_end_matches(')');
        let extract_field = |key: &str| -> String {
            let pat = format!("{key}=\"");
            let Some(pos) = body.find(&pat) else {
                return String::new();
            };
            let after = &body[pos + pat.len()..];
            let end = after.find('"').unwrap_or(after.len());
            after[..end].to_string()
        };
        let name = extract_field("Name");
        let map = extract_field("Map");
        let content_path = extract_field("Path");
        let steam_id = extract_field("ID");
        if !name.is_empty() {
            out.push(MountedDlcMap {
                name,
                map,
                content_path,
                steam_id,
            });
        }
    }
    out
}

/// Summary of non-IoStore assets shipped in `pakchunk0-Windows[Server].pak` (shaders, fonts, AssetRegistry, INIs).
#[derive(Debug, Clone, Default)]
pub struct PakAssetInventory {
    pub pak_entries: usize,
    pub global_shader_caches: Vec<String>,
    pub font_files: usize,
    pub ini_files: usize,
    pub asset_registry_bytes: u64,
    pub mounted_dlcs: Vec<MountedDlcMap>,
}

impl PakAssetInventory {
    pub fn scan_pak(pak_path: &Path) -> Result<Self, String> {
        let (pak, mut f) = PakArchive::open(pak_path)?;
        let mut inv = Self {
            pak_entries: pak.entries.len(),
            ..Default::default()
        };
        for e in &pak.entries {
            let lower = e.path.to_ascii_lowercase();
            if lower.contains("globalshadercache") || lower.ends_with(".ushaderbytecode") {
                inv.global_shader_caches.push(e.path.clone());
            }
            if lower.ends_with(".ufont") || lower.ends_with(".ttf") || lower.ends_with(".otf") {
                inv.font_files += 1;
            }
            if lower.ends_with(".ini") {
                inv.ini_files += 1;
            }
            if lower.ends_with("assetregistry.bin") {
                inv.asset_registry_bytes = e.uncompressed_size;
            }
        }
        if let Ok(Some(win_ini)) =
            pak.read_text_by_suffix(&mut f, "ShooterGame/Config/Windows/WindowsEngine.ini")
        {
            inv.mounted_dlcs = parse_mounted_dlcs(&win_ini);
        }
        Ok(inv)
    }
}
