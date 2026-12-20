//! ASE cooked packages (`.uasset` / `.umap` in `ShooterGame/Content`, 22 GB, 137,104 files on the
//! game host) read and written byte for byte: module 2 of the native Rust server (Stage 88), the
//! content every other module needs (class defaults, Blueprint bytecode, level actors).
//!
//! Step 1, the package header: [`summary::Summary`], then the tables at the offsets it names (names,
//! imports, exports, depends, string asset references, asset registry data). Every byte of
//! `[0, TotalHeaderSize)` must belong to exactly one parsed table; bytes that do not are kept as
//! [`Region::Gap`] and fail the check, so nothing is skipped silently. The truth check is
//! [`Package::check`]: the header written back from the parsed tables equals the file's bytes,
//! the exports' serial data tile `[TotalHeaderSize, BulkDataStartOffset)` in order, and the file
//! ends with the package tag. `arkpkg roundtrip <Content dir>` runs it over every package.
//!
//! Layout (ASE, measured): `FObjectExport` serializes `SerialSize`/`SerialOffset` as 64-bit from ARK's
//! `FileVersionUE4` 405 (the stock content: 76 bytes per export) and 32-bit before it (mods cooked
//! at 404: 68 bytes); `FObjectImport` is 28 bytes; names are bare `FString`s (no hashes in 4.5).
//!
//! Step 2, each export's tagged properties and object GUID: [`props`]. `arkpkg props <dir>`
//! writes every export back from its decoded values and reports what is still raw.
//!
//! Step 3, class-definition exports (Blueprint classes, functions, properties, structs, enums):
//! [`fields`], with their Blueprint bytecode as tokens ([`script`]). `arkpkg fields <dir>` decodes
//! every one, checks each script's tokens against both stored sizes and writes them back. Then the
//! class defaults: [`defaults`] checks every default object's decoded values against what a stock
//! server loaded (`arkpkg defaults <class-defaults.txt> <Content dir>`).
pub mod defaults;
pub mod fields;
pub mod item_cdo;
pub mod class_names;
pub mod level;
pub mod props;
pub mod script;
pub mod summary;

use summary::Summary;
use ue_archive::{ArkStr, NameRef, Reader, Writer};

/// ARK's file version from which export serial sizes and offsets are 64-bit (UE4 itself: 511).
pub const VER_ARK_64BIT_EXPORT_SERIAL: i32 = 405;

/// A reference to an export (`> 0`, 1-based), an import (`< 0`, `-1` = first), or nothing (0).
pub type PackageIndex = i32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub class_package: NameRef,
    pub class_name: NameRef,
    pub outer: PackageIndex,
    pub object_name: NameRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub class: PackageIndex,
    pub super_index: PackageIndex,
    pub outer: PackageIndex,
    pub object_name: NameRef,
    pub object_flags: u32,
    pub serial_size: i64,
    pub serial_offset: i64,
    pub forced_export: i32,
    pub not_for_client: i32,
    pub not_for_server: i32,
    pub package_guid: [u8; 16],
    pub package_flags: u32,
    pub not_for_editor_game: i32,
}

/// One object path and its tags in the package's asset registry block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetData {
    pub object_path: ArkStr,
    pub class_name: ArkStr,
    pub tags: Vec<(ArkStr, ArkStr)>,
}

/// `FWorldTileInfo` as a 4.5 map package writes it after its header tables (2,257 of the 2,284 maps on
/// the host): tile position, bounds, layer, parent tile, LOD list and z-order. Floats are kept as bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldTileInfo {
    pub position: (i32, i32),
    /// Min xyz, max xyz (`FBox`), then its valid byte.
    pub bounds: [u32; 6],
    pub bounds_valid: u8,
    pub layer_name: ArkStr,
    pub layer_reserved0: i32,
    pub layer_reserved1: (i32, i32),
    pub streaming_distance: i32,
    pub distance_streaming_enabled: i32,
    pub hide_in_tile_view: i32,
    pub parent_tile_package_name: ArkStr,
    /// `FWorldTileLODInfo`: relative streaming distance, two reserved floats, two reserved ints.
    pub lod_list: Vec<[u32; 5]>,
    pub z_order: i32,
}

impl WorldTileInfo {
    /// Stock `FWorldTileInfo::Read`
    fn read(t: &mut Reader) -> Result<WorldTileInfo, String> {
        let position = (t.i32()?, t.i32()?);
        let mut bounds = [0u32; 6];
        for b in &mut bounds {
            *b = t.u32()?;
        }
        let bounds_valid = t.u8()?;
        let (layer_name, layer_reserved0, layer_reserved1) = (t.string()?, t.i32()?, (t.i32()?, t.i32()?));
        let (streaming_distance, distance_streaming_enabled) = (t.i32()?, t.i32()?);
        let (hide_in_tile_view, parent_tile_package_name) = (t.i32()?, t.string()?);
        let n = t.count()?;
        let mut lod_list = Vec::with_capacity(n);
        for _ in 0..n {
            let mut l = [0u32; 5];
            for v in &mut l {
                *v = t.u32()?;
            }
            lod_list.push(l);
        }
        let z_order = t.i32()?;
        Ok(WorldTileInfo { position, bounds, bounds_valid, layer_name, layer_reserved0, layer_reserved1, streaming_distance, distance_streaming_enabled, hide_in_tile_view, parent_tile_package_name, lod_list, z_order })
    }

    fn write(&self, w: &mut Writer) {
        w.i32(self.position.0);
        w.i32(self.position.1);
        self.bounds.iter().for_each(|&b| w.u32(b));
        w.u8(self.bounds_valid);
        w.string(&self.layer_name);
        for v in [self.layer_reserved0, self.layer_reserved1.0, self.layer_reserved1.1, self.streaming_distance, self.distance_streaming_enabled, self.hide_in_tile_view] {
            w.i32(v);
        }
        w.string(&self.parent_tile_package_name);
        w.count(self.lod_list.len());
        self.lod_list.iter().flatten().for_each(|&v| w.u32(v));
        w.i32(self.z_order);
    }
}

/// What each header byte range holds, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    Summary,
    Names,
    Imports,
    Exports,
    Depends,
    StringAssetRefs,
    AssetRegistry,
    WorldTileInfo,
    /// Bytes no parsed table accounts for (a failed check).
    Gap(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub summary: Summary,
    pub names: Vec<ArkStr>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    pub depends: Vec<Vec<PackageIndex>>,
    pub string_asset_refs: Vec<ArkStr>,
    pub asset_registry: Vec<AssetData>,
    /// A map package's world composition tile (`FWorldTileInfo`), when the summary points at one.
    pub world_tile: Option<WorldTileInfo>,
    /// Header regions as `(start, end, what)`, ascending and contiguous from 0 to `TotalHeaderSize`.
    pub regions: Vec<(usize, usize, Region)>,
}

fn offset(v: i64, what: &str, len: usize) -> Result<usize, String> {
    usize::try_from(v).ok().filter(|&o| o <= len).ok_or_else(|| format!("{what} offset {v} outside the file ({len} bytes)"))
}

impl Package {
    pub fn read(b: &[u8]) -> Result<Package, String> {
        let mut r = Reader::new(b);
        let summary = Summary::read(&mut r)?;
        let s = &summary;
        if !s.compressed_chunks.is_empty() {
            return Err(format!("compressed package ({} chunks, flags {:#x}): not decoded", s.compressed_chunks.len(), s.compression_flags));
        }
        let header_end = offset(s.total_header_size.into(), "TotalHeaderSize", b.len())?;
        let mut regions = vec![(0, r.pos(), Region::Summary)];
        let mut table = |off: i32, what: Region, read: &mut dyn FnMut(&mut Reader) -> Result<(), String>| -> Result<(), String> {
            let start = offset(off.into(), &format!("{what:?}"), header_end)?;
            let mut t = Reader::at(&b[..header_end], start);
            read(&mut t).map_err(|e| format!("{what:?} at {start}: {e}"))?;
            regions.push((start, t.pos(), what));
            Ok(())
        };
        let mut names = Vec::new();
        table(s.name_offset, Region::Names, &mut |t| {
            for _ in 0..s.name_count {
                names.push(t.string()?);
            }
            Ok(())
        })?;
        let mut imports = Vec::new();
        table(s.import_offset, Region::Imports, &mut |t| {
            for _ in 0..s.import_count {
                imports.push(Import { class_package: t.name()?, class_name: t.name()?, outer: t.i32()?, object_name: t.name()? });
            }
            Ok(())
        })?;
        let mut exports = Vec::new();
        let wide = s.file_version_ue4 >= VER_ARK_64BIT_EXPORT_SERIAL;
        table(s.export_offset, Region::Exports, &mut |t| {
            for _ in 0..s.export_count {
                exports.push(Export {
                    class: t.i32()?,
                    super_index: t.i32()?,
                    outer: t.i32()?,
                    object_name: t.name()?,
                    object_flags: t.u32()?,
                    serial_size: if wide { t.i64()? } else { t.i32()?.into() },
                    serial_offset: if wide { t.i64()? } else { t.i32()?.into() },
                    forced_export: t.i32()?,
                    not_for_client: t.i32()?,
                    not_for_server: t.i32()?,
                    package_guid: t.guid()?,
                    package_flags: t.u32()?,
                    not_for_editor_game: t.i32()?,
                });
            }
            Ok(())
        })?;
        let mut depends = Vec::new();
        if s.depends_offset > 0 {
            table(s.depends_offset, Region::Depends, &mut |t| {
                for _ in 0..s.export_count {
                    let n = t.count()?;
                    depends.push((0..n).map(|_| t.i32()).collect::<Result<Vec<_>, _>>()?);
                }
                Ok(())
            })?;
        }
        let mut string_asset_refs = Vec::new();
        if let Some((n, off)) = s.string_asset_refs
            && off > 0
        {
            table(off, Region::StringAssetRefs, &mut |t| {
                for _ in 0..n {
                    string_asset_refs.push(t.string()?);
                }
                Ok(())
            })?;
        }
        let mut asset_registry = Vec::new();
        if let Some(off) = s.asset_registry_data_offset.filter(|&o| o > 0) {
            table(off, Region::AssetRegistry, &mut |t| {
                let n = t.count()?;
                for _ in 0..n {
                    let (object_path, class_name) = (t.string()?, t.string()?);
                    let tags = (0..t.count()?).map(|_| Ok((t.string()?, t.string()?))).collect::<Result<Vec<_>, String>>()?;
                    asset_registry.push(AssetData { object_path, class_name, tags });
                }
                Ok(())
            })?;
        }
        let mut world_tile = None;
        if let Some(off) = s.world_tile_info_data_offset.filter(|&o| o > 0) {
            table(off, Region::WorldTileInfo, &mut |t| {
                world_tile = Some(WorldTileInfo::read(t)?);
                Ok(())
            })?;
        }
        regions.sort_by_key(|&(start, end, _)| (start, end));
        let mut tiled = Vec::with_capacity(regions.len() + 1);
        let mut at = 0;
        for (start, end, what) in regions {
            if start < at {
                return Err(format!("{what:?} [{start}, {end}) overlaps the region before it (ends at {at})"));
            }
            if start > at {
                tiled.push((at, start, Region::Gap(b[at..start].to_vec())));
            }
            tiled.push((start, end, what));
            at = end;
        }
        if at < header_end {
            tiled.push((at, header_end, Region::Gap(b[at..header_end].to_vec())));
        }
        Ok(Package { summary, names, imports, exports, depends, string_asset_refs, asset_registry, world_tile, regions: tiled })
    }

    /// The header written back from the parsed tables, region by region in file order.
    pub fn write_header(&self) -> Vec<u8> {
        let mut w = Writer::default();
        for (_, _, what) in &self.regions {
            match what {
                Region::Summary => self.summary.write(&mut w),
                Region::Names => self.names.iter().for_each(|n| w.string(n)),
                Region::Imports => {
                    for i in &self.imports {
                        w.name(i.class_package);
                        w.name(i.class_name);
                        w.i32(i.outer);
                        w.name(i.object_name);
                    }
                }
                Region::Exports => {
                    let wide = self.summary.file_version_ue4 >= VER_ARK_64BIT_EXPORT_SERIAL;
                    for e in &self.exports {
                        for v in [e.class, e.super_index, e.outer] {
                            w.i32(v);
                        }
                        w.name(e.object_name);
                        w.u32(e.object_flags);
                        if wide {
                            w.i64(e.serial_size);
                            w.i64(e.serial_offset);
                        } else {
                            // Read from 32 bits, so they fit.
                            w.i32(e.serial_size as i32);
                            w.i32(e.serial_offset as i32);
                        }
                        for v in [e.forced_export, e.not_for_client, e.not_for_server] {
                            w.i32(v);
                        }
                        w.bytes(&e.package_guid);
                        w.u32(e.package_flags);
                        w.i32(e.not_for_editor_game);
                    }
                }
                Region::Depends => {
                    for d in &self.depends {
                        w.count(d.len());
                        d.iter().for_each(|&i| w.i32(i));
                    }
                }
                Region::StringAssetRefs => self.string_asset_refs.iter().for_each(|s| w.string(s)),
                Region::AssetRegistry => {
                    w.count(self.asset_registry.len());
                    for a in &self.asset_registry {
                        w.string(&a.object_path);
                        w.string(&a.class_name);
                        w.count(a.tags.len());
                        for (k, v) in &a.tags {
                            w.string(k);
                            w.string(v);
                        }
                    }
                }
                Region::WorldTileInfo => {
                    if let Some(t) = &self.world_tile {
                        t.write(&mut w);
                    }
                }
                Region::Gap(raw) => w.bytes(raw),
            }
        }
        w.into_vec()
    }

    /// A name reference as text (`Name` or `Name_N-1` for instance N > 0).
    pub fn name(&self, n: NameRef) -> String {
        let base = usize::try_from(n.index).ok().and_then(|i| self.names.get(i)).map(|s| s.to_string_lossy()).unwrap_or_else(|| format!("<name {}>", n.index));
        if n.instance > 0 { format!("{base}_{}", n.instance - 1) } else { base }
    }

    /// The class name of export `e` (an import's object name, or another export's).
    pub fn class_of(&self, e: &Export) -> String {
        match e.class {
            0 => "Class".into(),
            i if i < 0 => self.imports.get((-i - 1) as usize).map(|x| self.name(x.object_name)).unwrap_or_else(|| format!("<import {i}>")),
            i => self.exports.get((i - 1) as usize).map(|x| self.name(x.object_name)).unwrap_or_else(|| format!("<export {i}>")),
        }
    }

    /// Step 1's truth check on the package bytes `b` this was read from.
    pub fn check(&self, b: &[u8]) -> HeaderCheck {
        let header_end = self.summary.total_header_size as usize;
        let written = self.write_header();
        let first_diff = written.iter().zip(&b[..header_end]).position(|(x, y)| x != y).or_else(|| (written.len() != header_end).then_some(written.len().min(header_end)));
        let gap_bytes = self.regions.iter().map(|(s, e, what)| if matches!(what, Region::Gap(_)) { e - s } else { 0 }).sum();
        let mut order: Vec<&Export> = self.exports.iter().collect();
        order.sort_by_key(|e| e.serial_offset);
        let mut at = header_end as i64;
        let mut tiling = None;
        for e in order {
            if e.serial_offset != at {
                tiling = Some(format!("export {} starts at {} where the one before ends at {at}", self.name(e.object_name), e.serial_offset));
                break;
            }
            at += e.serial_size;
        }
        if tiling.is_none() && at != self.summary.bulk_data_start() {
            tiling = Some(format!("exports end at {at}, BulkDataStartOffset is {}", self.summary.bulk_data_start()));
        }
        let tail_tag = b.len() >= 4 && u32::from_le_bytes(b[b.len() - 4..].try_into().expect("4 bytes")) == summary::PACKAGE_FILE_TAG;
        HeaderCheck { header_bytes: header_end, first_diff, gap_bytes, tiling, tail_tag }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderCheck {
    pub header_bytes: usize,
    /// First offset where the written header differs from the file (None: identical).
    pub first_diff: Option<usize>,
    /// Header bytes no parsed table accounts for.
    pub gap_bytes: usize,
    /// Why the exports do not tile the data region (None: they do).
    pub tiling: Option<String>,
    /// The file ends with the package tag.
    pub tail_tag: bool,
}

impl HeaderCheck {
    pub fn ok(&self) -> bool {
        self.first_diff.is_none() && self.gap_bytes == 0 && self.tiling.is_none() && self.tail_tag
    }
}

#[cfg(test)]
mod tests;
