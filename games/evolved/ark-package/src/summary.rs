//! `FPackageFileSummary` as ASE writes it, field order and version gates as the server's own
//! `operator<<(FArchive&, FPackageFileSummary&)` (`ShooterGameServer.pdb` 0x1fafe20) reads them:
//! UE 4.5 plus ARK's 64-bit `PackageID` after `PackageSource` (+0xa8; 0x1234 in the stock content),
//! serialized only when the licensee version is 10 or more and the package is versioned. An
//! unversioned package (all versions 0) is read as UE4 402, licensee 8. Content on the host: 115,735
//! stock packages at 405/10, mods at 405/10 and 404/10, localization fonts at 402/5 and unversioned.
use ue_archive::{ArkStr, Reader, Writer};

pub const PACKAGE_FILE_TAG: u32 = 0x9E2A_83C1;
// Version gates, each a `cmp` in the server's summary serializer.
const VER_ASSET_REGISTRY_OFFSET: i32 = 112;
const VER_BULK_DATA_OFFSET: i32 = 212;
const VER_WORLD_LEVEL_INFO: i32 = 224;
const VER_CHUNK_ID: i32 = 278;
const VER_CHUNK_ID_ARRAY: i32 = 326;
const VER_ENGINE_VERSION_OBJECT: i32 = 336;
const VER_STRING_ASSET_REFS: i32 = 384;
const LICENSEE_PACKAGE_ID: i32 = 10;
/// What the engine reads an unversioned package as.
const UNVERSIONED_AS: (i32, i32) = (402, 8);

/// One custom version, in the form the legacy file version selects (-2: enum tags, -3 to -5: GUIDs
/// with a friendly name, -6 and below: GUIDs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomVersion {
    Enum { tag: i32, version: i32 },
    Guid { key: [u8; 16], version: i32, name: ArkStr },
    Optimized { key: [u8; 16], version: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressedChunk {
    pub uncompressed_offset: i32,
    pub uncompressed_size: i32,
    pub compressed_offset: i32,
    pub compressed_size: i32,
}

/// `FEngineVersion` from `VER_UE4_ENGINE_VERSION_OBJECT`; before it only `changelist` is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub changelist: u32,
    pub branch: ArkStr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub legacy_file_version: i32,
    pub legacy_ue3_version: Option<i32>,
    pub file_version_ue4: i32,
    pub file_version_licensee_ue4: i32,
    pub custom_versions: Vec<CustomVersion>,
    pub total_header_size: i32,
    pub folder_name: ArkStr,
    pub package_flags: u32,
    pub name_count: i32,
    pub name_offset: i32,
    pub export_count: i32,
    pub export_offset: i32,
    pub import_count: i32,
    pub import_offset: i32,
    pub depends_offset: i32,
    /// (count, offset) from `VER_UE4_ADD_STRING_ASSET_REFERENCES_MAP`.
    pub string_asset_refs: Option<(i32, i32)>,
    pub thumbnail_table_offset: i32,
    pub guid: [u8; 16],
    /// (export count, name count) per generation.
    pub generations: Vec<(i32, i32)>,
    pub engine_version: EngineVersion,
    pub compression_flags: u32,
    pub compressed_chunks: Vec<CompressedChunk>,
    pub package_source: u32,
    /// ARK's package id: absent below licensee 10 and in unversioned packages.
    pub package_id: Option<u64>,
    pub additional_packages_to_cook: Vec<ArkStr>,
    /// Texture allocation count (legacy file version above -7); cooked ASE content always has 0.
    pub texture_allocations: Option<i32>,
    pub asset_registry_data_offset: Option<i32>,
    pub bulk_data_start_offset: Option<i64>,
    pub world_tile_info_data_offset: Option<i32>,
    pub chunk_ids: ChunkIds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkIds {
    None,
    One(i32),
    Array(Vec<i32>),
}

impl Summary {
    /// All three versions 0: the engine reads the package as [`UNVERSIONED_AS`].
    pub fn unversioned(&self) -> bool {
        self.legacy_ue3_version.unwrap_or(0) == 0 && self.file_version_ue4 == 0 && self.file_version_licensee_ue4 == 0
    }

    /// The UE4 and licensee versions the version gates use.
    pub fn gate_versions(&self) -> (i32, i32) {
        if self.unversioned() { UNVERSIONED_AS } else { (self.file_version_ue4, self.file_version_licensee_ue4) }
    }

    pub fn bulk_data_start(&self) -> i64 {
        self.bulk_data_start_offset.unwrap_or(0)
    }
}

impl Summary {
    pub fn read(r: &mut Reader) -> Result<Summary, String> {
        let tag = r.u32()?;
        if tag != PACKAGE_FILE_TAG {
            return Err(format!("not a package (tag {tag:#x})"));
        }
        let legacy_file_version = r.i32()?;
        if !(-7..=-2).contains(&legacy_file_version) {
            return Err(format!("legacy file version {legacy_file_version} (ASE content is -3)"));
        }
        let legacy_ue3_version = if legacy_file_version != -4 { Some(r.i32()?) } else { None };
        let file_version_ue4 = r.i32()?;
        let file_version_licensee_ue4 = r.i32()?;
        let unversioned = legacy_ue3_version.unwrap_or(0) == 0 && file_version_ue4 == 0 && file_version_licensee_ue4 == 0;
        let (ver, lic) = if unversioned { UNVERSIONED_AS } else { (file_version_ue4, file_version_licensee_ue4) };
        let n = r.count()?;
        let mut custom_versions = Vec::with_capacity(n);
        for _ in 0..n {
            custom_versions.push(match legacy_file_version {
                -2 => CustomVersion::Enum { tag: r.i32()?, version: r.i32()? },
                -5..=-3 => CustomVersion::Guid { key: r.guid()?, version: r.i32()?, name: r.string()? },
                _ => CustomVersion::Optimized { key: r.guid()?, version: r.i32()? },
            });
        }
        let total_header_size = r.i32()?;
        let folder_name = r.string()?;
        let package_flags = r.u32()?;
        let (name_count, name_offset) = (r.i32()?, r.i32()?);
        let (export_count, export_offset) = (r.i32()?, r.i32()?);
        let (import_count, import_offset) = (r.i32()?, r.i32()?);
        let depends_offset = r.i32()?;
        let string_asset_refs = if ver >= VER_STRING_ASSET_REFS { Some((r.i32()?, r.i32()?)) } else { None };
        let thumbnail_table_offset = r.i32()?;
        let guid = r.guid()?;
        let n = r.count()?;
        let mut generations = Vec::with_capacity(n);
        for _ in 0..n {
            generations.push((r.i32()?, r.i32()?));
        }
        let engine_version = if ver >= VER_ENGINE_VERSION_OBJECT {
            EngineVersion { major: r.u16()?, minor: r.u16()?, patch: r.u16()?, changelist: r.u32()?, branch: r.string()? }
        } else {
            EngineVersion { major: 0, minor: 0, patch: 0, changelist: r.u32()?, branch: ArkStr::Empty }
        };
        let compression_flags = r.u32()?;
        let n = r.count()?;
        let mut compressed_chunks = Vec::with_capacity(n);
        for _ in 0..n {
            compressed_chunks.push(CompressedChunk { uncompressed_offset: r.i32()?, uncompressed_size: r.i32()?, compressed_offset: r.i32()?, compressed_size: r.i32()? });
        }
        let package_source = r.u32()?;
        let package_id = if lic >= LICENSEE_PACKAGE_ID && !unversioned { Some(r.u64()?) } else { None };
        let n = r.count()?;
        let mut additional_packages_to_cook = Vec::with_capacity(n);
        for _ in 0..n {
            additional_packages_to_cook.push(r.string()?);
        }
        // `FTextureAllocations::TextureTypes`, a TArray. Every package the stock engine cooked has none.
        let texture_allocations = if legacy_file_version > -7 { Some(r.i32()?) } else { None };
        if let Some(n) = texture_allocations.filter(|&n| n != 0) {
            return Err(format!("texture allocation count {n} where every stock-cooked package has 0 (FTextureType entries not decoded)"));
        }
        let asset_registry_data_offset = if ver >= VER_ASSET_REGISTRY_OFFSET { Some(r.i32()?) } else { None };
        let bulk_data_start_offset = if ver >= VER_BULK_DATA_OFFSET { Some(r.i64()?) } else { None };
        let world_tile_info_data_offset = if ver >= VER_WORLD_LEVEL_INFO { Some(r.i32()?) } else { None };
        let chunk_ids = if ver >= VER_CHUNK_ID_ARRAY {
            let n = r.count()?;
            ChunkIds::Array((0..n).map(|_| r.i32()).collect::<Result<Vec<_>, _>>()?)
        } else if ver >= VER_CHUNK_ID {
            ChunkIds::One(r.i32()?)
        } else {
            ChunkIds::None
        };
        Ok(Summary {
            legacy_file_version,
            legacy_ue3_version,
            file_version_ue4,
            file_version_licensee_ue4,
            custom_versions,
            total_header_size,
            folder_name,
            package_flags,
            name_count,
            name_offset,
            export_count,
            export_offset,
            import_count,
            import_offset,
            depends_offset,
            string_asset_refs,
            thumbnail_table_offset,
            guid,
            generations,
            engine_version,
            compression_flags,
            compressed_chunks,
            package_source,
            package_id,
            additional_packages_to_cook,
            texture_allocations,
            asset_registry_data_offset,
            bulk_data_start_offset,
            world_tile_info_data_offset,
            chunk_ids,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(PACKAGE_FILE_TAG);
        w.i32(self.legacy_file_version);
        if let Some(v) = self.legacy_ue3_version {
            w.i32(v);
        }
        w.i32(self.file_version_ue4);
        w.i32(self.file_version_licensee_ue4);
        w.count(self.custom_versions.len());
        for c in &self.custom_versions {
            match c {
                CustomVersion::Enum { tag, version } => {
                    w.i32(*tag);
                    w.i32(*version);
                }
                CustomVersion::Guid { key, version, name } => {
                    w.bytes(key);
                    w.i32(*version);
                    w.string(name);
                }
                CustomVersion::Optimized { key, version } => {
                    w.bytes(key);
                    w.i32(*version);
                }
            }
        }
        w.i32(self.total_header_size);
        w.string(&self.folder_name);
        w.u32(self.package_flags);
        for v in [self.name_count, self.name_offset, self.export_count, self.export_offset, self.import_count, self.import_offset, self.depends_offset] {
            w.i32(v);
        }
        if let Some((n, off)) = self.string_asset_refs {
            w.i32(n);
            w.i32(off);
        }
        w.i32(self.thumbnail_table_offset);
        w.bytes(&self.guid);
        w.count(self.generations.len());
        for (e, n) in &self.generations {
            w.i32(*e);
            w.i32(*n);
        }
        let (ver, lic) = self.gate_versions();
        let ev = &self.engine_version;
        if ver >= VER_ENGINE_VERSION_OBJECT {
            w.u16(ev.major);
            w.u16(ev.minor);
            w.u16(ev.patch);
            w.u32(ev.changelist);
            w.string(&ev.branch);
        } else {
            w.u32(ev.changelist);
        }
        w.u32(self.compression_flags);
        w.count(self.compressed_chunks.len());
        for c in &self.compressed_chunks {
            for v in [c.uncompressed_offset, c.uncompressed_size, c.compressed_offset, c.compressed_size] {
                w.i32(v);
            }
        }
        w.u32(self.package_source);
        if lic >= LICENSEE_PACKAGE_ID && !self.unversioned() {
            w.u64(self.package_id.unwrap_or(0));
        }
        w.count(self.additional_packages_to_cook.len());
        for s in &self.additional_packages_to_cook {
            w.string(s);
        }
        if let Some(n) = self.texture_allocations {
            w.i32(n);
        }
        if let Some(v) = self.asset_registry_data_offset {
            w.i32(v);
        }
        if let Some(v) = self.bulk_data_start_offset {
            w.i64(v);
        }
        if let Some(v) = self.world_tile_info_data_offset {
            w.i32(v);
        }
        match &self.chunk_ids {
            ChunkIds::None => {}
            ChunkIds::One(id) => w.i32(*id),
            ChunkIds::Array(ids) => {
                w.count(ids.len());
                ids.iter().for_each(|&id| w.i32(id));
            }
        }
    }
}
