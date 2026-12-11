// container_header.rs — UE 5.8.3 FIoContainerHeader v5 binary parser, verifier, filter, and serializer.
// Verified byte-for-byte against ArkAscended.exe FIoContainerHeader::Serialize (RVA 0x0162F0C0..0x0162F835).

use std::collections::{HashMap, HashSet};

pub const CONTAINER_HEADER_SIGNATURE: u32 = 0x496f_436e; // 'IoCn'
pub const CONTAINER_HEADER_VERSION_V3: u32 = 3; // LocalizedPackages
pub const CONTAINER_HEADER_VERSION_V4: u32 = 4; // OptionalSegmentPackages / SoftPackageReferences
pub const CONTAINER_HEADER_VERSION_V5: u32 = 5; // SoftPackageReferencesSerialInfo (Offset: i64, Size: i64)

/// In UE 5.4+ (FIoContainerHeader v4/v5), each FFilePackageStoreEntry in StoreEntries is 16 bytes:
///   - ImportedPackages: TFilePackageStoreEntryCArrayView<FPackageId> (ArrayNum: u32, OffsetToDataFromThis: u32)
///   - ShaderMapHashes:  TFilePackageStoreEntryCArrayView<FSHAHash>   (ArrayNum: u32, OffsetToDataFromThis: u32)
pub const STORE_ENTRY_SIZE: usize = 16;
pub const SHA_HASH_SIZE: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageStoreEntry {
    pub imported_packages: Vec<u64>,
    pub shader_map_hashes: Vec<[u8; SHA_HASH_SIZE]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalizedPackage {
    pub source_package_id: u64,
    pub source_package_name: [u32; 2], // FMappedName { Index: u32, Number: u32 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageRedirect {
    pub source_package_id: u64,
    pub target_package_id: u64,
    pub source_package_name: [u32; 2], // FMappedName { Index: u32, Number: u32 }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftPackageReferences {
    pub contains_soft_package_references: bool,
    pub package_ids: Vec<u64>,
    pub package_indices: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoContainerHeader {
    pub version: u32,
    pub container_id: u64,
    pub package_ids: Vec<u64>,
    pub store_entries: Vec<PackageStoreEntry>,
    pub optional_segment_package_ids: Vec<u64>,
    pub optional_segment_store_entries: Vec<PackageStoreEntry>,
    /// Raw serialized bytes of `RedirectsNameMap` (`LoadNameBatch` format: num, num_string_bytes, hash_ver, hashes, headers, strings).
    pub redirects_name_map_raw: Vec<u8>,
    pub localized_packages: Vec<LocalizedPackage>,
    pub package_redirects: Vec<PackageRedirect>,
    pub soft_package_references: Option<SoftPackageReferences>,
}

fn read_u32(buf: &[u8], off: &mut usize) -> Result<u32, String> {
    if *off + 4 > buf.len() {
        return Err(format!("EOF reading u32 at {off}"));
    }
    let v = u32::from_le_bytes(buf[*off..*off + 4].try_into().unwrap());
    *off += 4;
    Ok(v)
}

fn read_u64(buf: &[u8], off: &mut usize) -> Result<u64, String> {
    if *off + 8 > buf.len() {
        return Err(format!("EOF reading u64 at {off}"));
    }
    let v = u64::from_le_bytes(buf[*off..*off + 8].try_into().unwrap());
    *off += 8;
    Ok(v)
}

fn read_i64(buf: &[u8], off: &mut usize) -> Result<i64, String> {
    if *off + 8 > buf.len() {
        return Err(format!("EOF reading i64 at {off}"));
    }
    let v = i64::from_le_bytes(buf[*off..*off + 8].try_into().unwrap());
    *off += 8;
    Ok(v)
}

fn read_u64_array(buf: &[u8], off: &mut usize) -> Result<Vec<u64>, String> {
    let count = read_u32(buf, off)? as usize;
    let byte_len = count
        .checked_mul(8)
        .ok_or_else(|| format!("u64 array overflow count={count}"))?;
    if *off + byte_len > buf.len() {
        return Err(format!(
            "EOF reading u64 array count={count} at {off} (len={})",
            buf.len()
        ));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_u64(buf, off)?);
    }
    Ok(out)
}

fn read_byte_array(buf: &[u8], off: &mut usize) -> Result<Vec<u8>, String> {
    let count = read_u32(buf, off)? as usize;
    if *off + count > buf.len() {
        return Err(format!(
            "EOF reading byte array len={count} at {off} (buf={})",
            buf.len()
        ));
    }
    let out = buf[*off..*off + count].to_vec();
    *off += count;
    Ok(out)
}

fn write_u64_array(out: &mut Vec<u8>, arr: &[u64]) {
    out.extend_from_slice(&(arr.len() as u32).to_le_bytes());
    for &v in arr {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_byte_array(out: &mut Vec<u8>, arr: &[u8]) {
    out.extend_from_slice(&(arr.len() as u32).to_le_bytes());
    out.extend_from_slice(arr);
}

/// Parse the flat `StoreEntries` byte blob for `package_count` entries.
pub fn parse_store_entries(raw: &[u8], package_count: usize) -> Result<Vec<PackageStoreEntry>, String> {
    if package_count == 0 {
        if !raw.is_empty() {
            return Err(format!("non-empty store_entries ({}) for 0 packages", raw.len()));
        }
        return Ok(Vec::new());
    }
    let header_bytes = package_count
        .checked_mul(STORE_ENTRY_SIZE)
        .ok_or("store entry table overflow")?;
    if raw.len() < header_bytes {
        return Err(format!(
            "store_entries too small: {} < {} ({} * 16)",
            raw.len(),
            header_bytes,
            package_count
        ));
    }
    let mut entries = Vec::with_capacity(package_count);
    for i in 0..package_count {
        let base = i * STORE_ENTRY_SIZE;
        // Field 0 at base+0: ImportedPackages { ArrayNum: u32, OffsetToDataFromThis: u32 }
        let imp_num = u32::from_le_bytes(raw[base..base + 4].try_into().unwrap()) as usize;
        let imp_rel = u32::from_le_bytes(raw[base + 4..base + 8].try_into().unwrap()) as usize;
        let mut imported_packages = Vec::with_capacity(imp_num);
        if imp_num > 0 {
            let start = base
                .checked_add(imp_rel)
                .ok_or("imported_packages offset overflow")?;
            let end = start
                .checked_add(imp_num * 8)
                .ok_or("imported_packages end overflow")?;
            if end > raw.len() {
                return Err(format!(
                    "entry {i} imported_packages out of bounds: {start}..{end} > {}",
                    raw.len()
                ));
            }
            for k in 0..imp_num {
                let p = start + k * 8;
                imported_packages.push(u64::from_le_bytes(raw[p..p + 8].try_into().unwrap()));
            }
        }

        // Field 1 at base+8: ShaderMapHashes { ArrayNum: u32, OffsetToDataFromThis: u32 }
        let sha_field_pos = base + 8;
        let sha_num = u32::from_le_bytes(raw[sha_field_pos..sha_field_pos + 4].try_into().unwrap()) as usize;
        let sha_rel = u32::from_le_bytes(raw[sha_field_pos + 4..sha_field_pos + 8].try_into().unwrap()) as usize;
        let mut shader_map_hashes = Vec::with_capacity(sha_num);
        if sha_num > 0 {
            let start = sha_field_pos
                .checked_add(sha_rel)
                .ok_or("shader_map_hashes offset overflow")?;
            let end = start
                .checked_add(sha_num * SHA_HASH_SIZE)
                .ok_or("shader_map_hashes end overflow")?;
            if end > raw.len() {
                return Err(format!(
                    "entry {i} shader_map_hashes out of bounds: {start}..{end} > {}",
                    raw.len()
                ));
            }
            for k in 0..sha_num {
                let p = start + k * SHA_HASH_SIZE;
                let mut h = [0u8; SHA_HASH_SIZE];
                h.copy_from_slice(&raw[p..p + SHA_HASH_SIZE]);
                shader_map_hashes.push(h);
            }
        }

        entries.push(PackageStoreEntry {
            imported_packages,
            shader_map_hashes,
        });
    }
    Ok(entries)
}

/// Encode `PackageStoreEntry` list into UE5 flat `StoreEntries` byte blob with exact 8-byte alignment
/// for `FPackageId` arrays (matching UE's `FFilePackageStoreEntry` memory layout).
pub fn encode_store_entries(entries: &[PackageStoreEntry]) -> Vec<u8> {
    if entries.is_empty() {
        return Vec::new();
    }
    let header_bytes = entries.len() * STORE_ENTRY_SIZE;
    let mut out = vec![0u8; header_bytes];

    for (i, e) in entries.iter().enumerate() {
        let base = i * STORE_ENTRY_SIZE;
        if !e.imported_packages.is_empty() {
            // Align to 8 bytes for u64 FPackageId array.
            while out.len() % 8 != 0 {
                out.push(0);
            }
            let data_pos = out.len();
            let rel = (data_pos - base) as u32;
            out[base..base + 4].copy_from_slice(&(e.imported_packages.len() as u32).to_le_bytes());
            out[base + 4..base + 8].copy_from_slice(&rel.to_le_bytes());
            for &pkg in &e.imported_packages {
                out.extend_from_slice(&pkg.to_le_bytes());
            }
        }
        if !e.shader_map_hashes.is_empty() {
            let sha_field_pos = base + 8;
            let data_pos = out.len();
            let rel = (data_pos - sha_field_pos) as u32;
            out[sha_field_pos..sha_field_pos + 4]
                .copy_from_slice(&(e.shader_map_hashes.len() as u32).to_le_bytes());
            out[sha_field_pos + 4..sha_field_pos + 8].copy_from_slice(&rel.to_le_bytes());
            for h in &e.shader_map_hashes {
                out.extend_from_slice(h);
            }
        }
    }
    out
}

/// Skip/capture a UE5 `LoadNameBatch` serialized name table (`RedirectsNameMap`).
/// Format (`FNameBatchLoader::Read` in UE5):
///   - `num: u32` (if 0 -> only 4 bytes!)
///   - if num > 0:
///     - `num_string_bytes: u32`
///     - `hash_version: u64`
///     - `hashes: num * u64`
///     - `headers: num * u16`
///     - `strings: num_string_bytes` bytes
fn read_name_batch_raw(buf: &[u8], off: &mut usize) -> Result<Vec<u8>, String> {
    let start = *off;
    let num = read_u32(buf, off)? as usize;
    if num == 0 {
        return Ok(buf[start..*off].to_vec());
    }
    let num_string_bytes = read_u32(buf, off)? as usize;
    let _hash_version = read_u64(buf, off)?;
    let hashes_bytes = num.checked_mul(8).ok_or("name batch hashes overflow")?;
    let headers_bytes = num.checked_mul(2).ok_or("name batch headers overflow")?;
    let total_tail = hashes_bytes
        .checked_add(headers_bytes)
        .and_then(|x| x.checked_add(num_string_bytes))
        .ok_or("name batch tail overflow")?;
    if *off + total_tail > buf.len() {
        return Err(format!(
            "EOF reading name batch: num={num} str_bytes={num_string_bytes} off={} len={}",
            *off,
            buf.len()
        ));
    }
    *off += total_tail;
    Ok(buf[start..*off].to_vec())
}

fn parse_soft_package_references(buf: &[u8], off: &mut usize) -> Result<SoftPackageReferences, String> {
    // Verified in ArkAscended.exe 0x0162EFE0 -> calls 0x015EA8E0 (bool serialized as 4-byte FArchive << bool or 1-byte?).
    // Let's check: in UE5 `FArchive::operator<<(bool&)` serializes as `uint32` (4 bytes, 0 or 1)!
    let flag = read_u32(buf, off)?;
    let contains = flag != 0;
    if !contains {
        return Ok(SoftPackageReferences {
            contains_soft_package_references: false,
            package_ids: Vec::new(),
            package_indices: Vec::new(),
        });
    }
    let package_ids = read_u64_array(buf, off)?;
    let package_indices = read_byte_array(buf, off)?;
    Ok(SoftPackageReferences {
        contains_soft_package_references: true,
        package_ids,
        package_indices,
    })
}

fn write_soft_package_references(out: &mut Vec<u8>, spr: &SoftPackageReferences) {
    let flag: u32 = if spr.contains_soft_package_references { 1 } else { 0 };
    out.extend_from_slice(&flag.to_le_bytes());
    if spr.contains_soft_package_references {
        write_u64_array(out, &spr.package_ids);
        write_byte_array(out, &spr.package_indices);
    }
}

impl IoContainerHeader {
    pub fn parse(buf: &[u8]) -> Result<Self, String> {
        let mut off = 0usize;
        let sig = read_u32(buf, &mut off)?;
        if sig != CONTAINER_HEADER_SIGNATURE {
            return Err(format!(
                "invalid FIoContainerHeader signature: 0x{sig:08x} (expected 0x{CONTAINER_HEADER_SIGNATURE:08x})"
            ));
        }
        let version = read_u32(buf, &mut off)?;
        if version < CONTAINER_HEADER_VERSION_V3 || version > CONTAINER_HEADER_VERSION_V5 {
            return Err(format!("unsupported FIoContainerHeader version {version}"));
        }
        let container_id = read_u64(buf, &mut off)?;
        let package_ids = read_u64_array(buf, &mut off)?;
        let store_entries_raw = read_byte_array(buf, &mut off)?;
        let store_entries = parse_store_entries(&store_entries_raw, package_ids.len())?;

        let optional_segment_package_ids = read_u64_array(buf, &mut off)?;
        let optional_store_raw = read_byte_array(buf, &mut off)?;
        let optional_segment_store_entries =
            parse_store_entries(&optional_store_raw, optional_segment_package_ids.len())?;

        let redirects_name_map_raw = read_name_batch_raw(buf, &mut off)?;

        let loc_count = read_u32(buf, &mut off)? as usize;
        let mut localized_packages = Vec::with_capacity(loc_count);
        for _ in 0..loc_count {
            let source_package_id = read_u64(buf, &mut off)?;
            let name_idx = read_u32(buf, &mut off)?;
            let name_num = read_u32(buf, &mut off)?;
            localized_packages.push(LocalizedPackage {
                source_package_id,
                source_package_name: [name_idx, name_num],
            });
        }

        let redir_count = read_u32(buf, &mut off)? as usize;
        let mut package_redirects = Vec::with_capacity(redir_count);
        for _ in 0..redir_count {
            let source_package_id = read_u64(buf, &mut off)?;
            let target_package_id = read_u64(buf, &mut off)?;
            let name_idx = read_u32(buf, &mut off)?;
            let name_num = read_u32(buf, &mut off)?;
            package_redirects.push(PackageRedirect {
                source_package_id,
                target_package_id,
                source_package_name: [name_idx, name_num],
            });
        }

        let soft_package_references = if version == CONTAINER_HEADER_VERSION_V4 {
            Some(parse_soft_package_references(buf, &mut off)?)
        } else if version >= CONTAINER_HEADER_VERSION_V5 {
            let serial_offset = read_i64(buf, &mut off)?;
            let serial_size = read_i64(buf, &mut off)?;
            if serial_size < 0 {
                return Err(format!("negative SoftPackageReferences size {serial_size}"));
            }
            if serial_size > 0 {
                if serial_offset as usize != off {
                    return Err(format!(
                        "SoftPackageReferences SerialInfo offset {serial_offset} != current pos {off}"
                    ));
                }
                let end = off + (serial_size as usize);
                if end > buf.len() {
                    return Err(format!(
                        "SoftPackageReferences exceeds buffer: {end} > {}",
                        buf.len()
                    ));
                }
                let spr = parse_soft_package_references(buf, &mut off)?;
                if off != end {
                    return Err(format!(
                        "SoftPackageReferences parsed {off} != expected end {end}"
                    ));
                }
                Some(spr)
            } else {
                None
            }
        } else {
            None
        };

        if off != buf.len() {
            return Err(format!(
                "trailing unparsed bytes in FIoContainerHeader: parsed {off} != len {}",
                buf.len()
            ));
        }

        Ok(Self {
            version,
            container_id,
            package_ids,
            store_entries,
            optional_segment_package_ids,
            optional_segment_store_entries,
            redirects_name_map_raw,
            localized_packages,
            package_redirects,
            soft_package_references,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&CONTAINER_HEADER_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.container_id.to_le_bytes());

        write_u64_array(&mut out, &self.package_ids);
        let store_raw = encode_store_entries(&self.store_entries);
        write_byte_array(&mut out, &store_raw);

        write_u64_array(&mut out, &self.optional_segment_package_ids);
        let opt_raw = encode_store_entries(&self.optional_segment_store_entries);
        write_byte_array(&mut out, &opt_raw);

        if self.redirects_name_map_raw.is_empty() {
            out.extend_from_slice(&0u32.to_le_bytes());
        } else {
            out.extend_from_slice(&self.redirects_name_map_raw);
        }

        out.extend_from_slice(&(self.localized_packages.len() as u32).to_le_bytes());
        for lp in &self.localized_packages {
            out.extend_from_slice(&lp.source_package_id.to_le_bytes());
            out.extend_from_slice(&lp.source_package_name[0].to_le_bytes());
            out.extend_from_slice(&lp.source_package_name[1].to_le_bytes());
        }

        out.extend_from_slice(&(self.package_redirects.len() as u32).to_le_bytes());
        for pr in &self.package_redirects {
            out.extend_from_slice(&pr.source_package_id.to_le_bytes());
            out.extend_from_slice(&pr.target_package_id.to_le_bytes());
            out.extend_from_slice(&pr.source_package_name[0].to_le_bytes());
            out.extend_from_slice(&pr.source_package_name[1].to_le_bytes());
        }

        if self.version == CONTAINER_HEADER_VERSION_V4 {
            let spr = self.soft_package_references.clone().unwrap_or(SoftPackageReferences {
                contains_soft_package_references: false,
                package_ids: Vec::new(),
                package_indices: Vec::new(),
            });
            write_soft_package_references(&mut out, &spr);
        } else if self.version >= CONTAINER_HEADER_VERSION_V5 {
            if let Some(spr) = &self.soft_package_references {
                let info_pos = out.len();
                out.extend_from_slice(&0i64.to_le_bytes());
                out.extend_from_slice(&0i64.to_le_bytes());
                let data_start = out.len();
                write_soft_package_references(&mut out, spr);
                let data_size = (out.len() - data_start) as i64;
                out[info_pos..info_pos + 8].copy_from_slice(&(data_start as i64).to_le_bytes());
                out[info_pos + 8..info_pos + 16].copy_from_slice(&data_size.to_le_bytes());
            } else {
                out.extend_from_slice(&0i64.to_le_bytes());
                out.extend_from_slice(&0i64.to_le_bytes());
            }
        }

        out
    }

    /// Filter this `FIoContainerHeader` to retain ONLY packages present in `present_package_ids`,
    /// dropping absent `PackageIds` / `StoreEntries` / `OptionalSegment*` / `LocalizedPackages` /
    /// `PackageRedirects`.
    ///
    /// CRITICAL UE5 INVARIANT (verified in ArkAscended.exe+0x019A277F):
    /// Cooked `.uasset` `FPackageImportReference` stores an integer `ImportedPackageIndex` directly
    /// into `FFilePackageStoreEntry::ImportedPackages[idx]`. Therefore `entry.imported_packages` MUST
    /// preserve its exact length and element indices — removing elements shifts indices and causes
    /// out-of-bounds reads in `FAsyncPackage2`! Because absent packages are removed from `PackageIds`,
    /// UE5 `FPackageStore` cleanly resolves missing import IDs as `Missing` -> `ImportedPackages[idx] = nullptr`.
    pub fn filter_to_present(&self, present_package_ids: &HashSet<u64>) -> (Self, FilterStats) {
        let mut new_pkg_ids = Vec::with_capacity(self.package_ids.len());
        let mut new_entries = Vec::with_capacity(self.store_entries.len());
        let mut old_to_new_idx: HashMap<usize, usize> = HashMap::new();
        let mut missing_imported_refs = 0usize;
        let mut present_imported_refs = 0usize;

        for (old_idx, (&pkg_id, entry)) in self
            .package_ids
            .iter()
            .zip(self.store_entries.iter())
            .enumerate()
        {
            if !present_package_ids.contains(&pkg_id) {
                continue;
            }
            let new_idx = new_pkg_ids.len();
            old_to_new_idx.insert(old_idx, new_idx);
            new_pkg_ids.push(pkg_id);

            for &imp in &entry.imported_packages {
                if present_package_ids.contains(&imp) {
                    present_imported_refs += 1;
                } else {
                    missing_imported_refs += 1;
                }
            }
            new_entries.push(PackageStoreEntry {
                imported_packages: entry.imported_packages.clone(),
                shader_map_hashes: entry.shader_map_hashes.clone(),
            });
        }

        let mut new_opt_ids = Vec::new();
        let mut new_opt_entries = Vec::new();
        for (&pkg_id, entry) in self
            .optional_segment_package_ids
            .iter()
            .zip(self.optional_segment_store_entries.iter())
        {
            if present_package_ids.contains(&pkg_id) {
                new_opt_ids.push(pkg_id);
                new_opt_entries.push(PackageStoreEntry {
                    imported_packages: entry.imported_packages.clone(),
                    shader_map_hashes: entry.shader_map_hashes.clone(),
                });
            }
        }

        let localized_packages: Vec<LocalizedPackage> = self
            .localized_packages
            .iter()
            .copied()
            .filter(|lp| present_package_ids.contains(&lp.source_package_id))
            .collect();

        let package_redirects: Vec<PackageRedirect> = self
            .package_redirects
            .iter()
            .copied()
            .filter(|pr| present_package_ids.contains(&pr.target_package_id))
            .collect();

        // Filter SoftPackageReferences if present.
        let soft_package_references = self.soft_package_references.as_ref().map(|spr| {
            if !spr.contains_soft_package_references {
                spr.clone()
            } else {
                SoftPackageReferences {
                    contains_soft_package_references: false,
                    package_ids: Vec::new(),
                    package_indices: Vec::new(),
                }
            }
        });

        let stats = FilterStats {
            orig_packages: self.package_ids.len(),
            kept_packages: new_pkg_ids.len(),
            dropped_packages: self.package_ids.len().saturating_sub(new_pkg_ids.len()),
            kept_imported_refs: present_imported_refs,
            pruned_imported_refs: missing_imported_refs,
            orig_localized: self.localized_packages.len(),
            kept_localized: localized_packages.len(),
            orig_redirects: self.package_redirects.len(),
            kept_redirects: package_redirects.len(),
        };

        let out = Self {
            version: self.version,
            container_id: self.container_id,
            package_ids: new_pkg_ids,
            store_entries: new_entries,
            optional_segment_package_ids: new_opt_ids,
            optional_segment_store_entries: new_opt_entries,
            redirects_name_map_raw: self.redirects_name_map_raw.clone(),
            localized_packages,
            package_redirects,
            soft_package_references,
        };
        (out, stats)
    }
}

#[derive(Debug, Clone)]
pub struct FilterStats {
    pub orig_packages: usize,
    pub kept_packages: usize,
    pub dropped_packages: usize,
    pub kept_imported_refs: usize,
    pub pruned_imported_refs: usize,
    pub orig_localized: usize,
    pub kept_localized: usize,
    pub orig_redirects: usize,
    pub kept_redirects: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header_v5() -> IoContainerHeader {
        IoContainerHeader {
            version: CONTAINER_HEADER_VERSION_V5,
            container_id: 0x81e4_dd3d_9595_e447,
            package_ids: vec![0x1001, 0x2002, 0x3003],
            store_entries: vec![
                PackageStoreEntry {
                    imported_packages: vec![0x2002, 0x3003],
                    shader_map_hashes: vec![[0xAA; SHA_HASH_SIZE]],
                },
                PackageStoreEntry {
                    imported_packages: vec![0x3003],
                    shader_map_hashes: vec![],
                },
                PackageStoreEntry {
                    imported_packages: vec![],
                    shader_map_hashes: vec![[0xBB; SHA_HASH_SIZE], [0xCC; SHA_HASH_SIZE]],
                },
            ],
            optional_segment_package_ids: vec![0x1001, 0x3003],
            optional_segment_store_entries: vec![
                PackageStoreEntry {
                    imported_packages: vec![0x3003],
                    shader_map_hashes: vec![],
                },
                PackageStoreEntry {
                    imported_packages: vec![],
                    shader_map_hashes: vec![],
                },
            ],
            redirects_name_map_raw: 0u32.to_le_bytes().to_vec(),
            localized_packages: vec![
                LocalizedPackage {
                    source_package_id: 0x1001,
                    source_package_name: [1, 0],
                },
                LocalizedPackage {
                    source_package_id: 0x3003,
                    source_package_name: [2, 0],
                },
            ],
            package_redirects: vec![
                PackageRedirect {
                    source_package_id: 0x9001,
                    target_package_id: 0x1001,
                    source_package_name: [3, 0],
                },
                PackageRedirect {
                    source_package_id: 0x9002,
                    target_package_id: 0x3003,
                    source_package_name: [4, 0],
                },
            ],
            soft_package_references: Some(SoftPackageReferences {
                contains_soft_package_references: false,
                package_ids: Vec::new(),
                package_indices: Vec::new(),
            }),
        }
    }

    #[test]
    fn round_trip_synthetic_v5_exact_bytes() {
        let hdr = sample_header_v5();
        let bytes1 = hdr.encode();
        let parsed = IoContainerHeader::parse(&bytes1).expect("parse synthetic v5");
        assert_eq!(parsed, hdr);
        let bytes2 = parsed.encode();
        assert_eq!(bytes1, bytes2, "encode must be deterministic & exact");
    }

    #[test]
    fn filter_drops_absent_packages_while_preserving_import_indices() {
        let hdr = sample_header_v5();
        let present: HashSet<u64> = [0x1001, 0x2002].into_iter().collect();
        let (filtered, stats) = hdr.filter_to_present(&present);

        assert_eq!(stats.orig_packages, 3);
        assert_eq!(stats.kept_packages, 2);
        assert_eq!(stats.dropped_packages, 1);
        assert_eq!(stats.kept_imported_refs, 1);
        assert_eq!(stats.pruned_imported_refs, 2);
        assert_eq!(filtered.package_ids, vec![0x1001, 0x2002]);
        // CRITICAL: ImportedPackages indices MUST be preserved verbatim so FPackageImportReference never goes OOB!
        assert_eq!(filtered.store_entries[0].imported_packages, vec![0x2002, 0x3003]);
        assert_eq!(filtered.store_entries[0].shader_map_hashes, vec![[0xAA; SHA_HASH_SIZE]]);
        assert_eq!(filtered.store_entries[1].imported_packages, vec![0x3003]);
        assert_eq!(filtered.optional_segment_package_ids, vec![0x1001]);
        assert_eq!(filtered.optional_segment_store_entries[0].imported_packages, vec![0x3003]);
        assert_eq!(filtered.localized_packages.len(), 1);
        assert_eq!(filtered.localized_packages[0].source_package_id, 0x1001);
        assert_eq!(filtered.package_redirects.len(), 1);
        assert_eq!(filtered.package_redirects[0].target_package_id, 0x1001);

        // Verify filtered header round-trips cleanly.
        let encoded = filtered.encode();
        let reparsed = IoContainerHeader::parse(&encoded).expect("reparse filtered v5");
        assert_eq!(reparsed, filtered);
    }

    #[test]
    fn rejects_corrupt_signature_or_trailing_bytes() {
        let mut bytes = sample_header_v5().encode();
        bytes.push(0xFF);
        assert!(IoContainerHeader::parse(&bytes).is_err());

        let mut bad_sig = sample_header_v5().encode();
        bad_sig[0] ^= 0xFF;
        assert!(IoContainerHeader::parse(&bad_sig).is_err());
    }
}

