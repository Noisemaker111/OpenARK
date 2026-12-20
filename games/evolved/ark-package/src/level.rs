//! Cooked package identity for direct exports of a world's persistent level.
use crate::{Package, PackageIndex, summary::Summary};
use std::collections::{HashMap, hash_map::Entry};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use ue_archive::Reader;

mod day_cycle;
pub use day_cycle::{DayCycleTrack, day_cycle_track};

/// Read the object tables without loading unrelated level bodies.
pub fn read_package_header(file: &mut (impl Read + Seek)) -> Option<(Package, usize, u64)> {
    let size = file.seek(SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    let mut bytes = vec![0; size.min(65_536) as usize];
    file.read_exact(&mut bytes).ok()?;
    let summary = Summary::read(&mut Reader::new(&bytes)).ok()?;
    let end = usize::try_from(summary.total_header_size).ok()?;
    if end > 32 * 1024 * 1024 || end as u64 > size {
        return None;
    }
    if end > bytes.len() {
        let start = bytes.len();
        bytes.resize(end, 0);
        file.read_exact(&mut bytes[start..]).ok()?;
    }
    Some((Package::read(&bytes[..end]).ok()?, end, size))
}

fn identifier(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn package_relative(package: &str) -> Option<&str> {
    let relative = package.get(6..)?;
    (package.get(..6)?.eq_ignore_ascii_case("/Game/") && relative.split('/').all(identifier)).then_some(relative)
}

fn cooked_file(root: &Path, relative: &Path) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let name = part.as_os_str();
        let exact = path.join(name);
        if exact.exists() {
            path = exact;
        } else {
            let mut entries = std::fs::read_dir(&path)
                .ok()?
                .flatten()
                .filter(|entry| entry.file_name().eq_ignore_ascii_case(name));
            path = entries.next()?.path();
            if entries.next().is_some() {
                return None;
            }
        }
    }
    Some(path)
}

pub fn persistent_level(package: &Package, world_name: &str) -> Option<PackageIndex> {
    let unique_export = |outer, name: &str, class: &str| {
        let mut matches = package.exports.iter().enumerate().filter(|(_, e)| {
            e.outer == outer && package.name(e.object_name).eq_ignore_ascii_case(name) && package.class_of(e) == class
        });
        let (index, _) = matches.next()?;
        matches.next().is_none().then_some(index as PackageIndex + 1)
    };
    unique_export(unique_export(0, world_name, "World")?, "PersistentLevel", "Level")
}

fn read_export(
    file: &mut (impl Read + Seek),
    header_end: usize,
    size: u64,
    export: &crate::Export,
) -> Option<Vec<u8>> {
    let offset = u64::try_from(export.serial_offset).ok()?;
    let len = usize::try_from(export.serial_size).ok()?;
    if offset < header_end as u64 || len > 4 * 1024 * 1024 || offset.checked_add(len as u64)? > size {
        return None;
    }
    let mut bytes = vec![0; len];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn level_actors(bytes: &[u8]) -> Option<Vec<PackageIndex>> {
    let mut native = Reader::new(bytes);
    // ULevel::Serialize writes an object reference before the serialized actor array.
    native.i32().ok()?;
    let count = usize::try_from(native.i32().ok()?).ok()?;
    if count == 0 || count > native.remaining() / 4 {
        return None;
    }
    (0..count).map(|_| native.i32().ok()).collect()
}

/// The actor selected by UWorld::GetWorldSettings from ULevel::Actors[0].
pub struct WorldSettingsExport {
    pub path: String,
    pub class_path: String,
    pub package_guid: [u8; 16],
    pub time_dilation: f32,
    pub matinee_time_dilation: f32,
    pub gravity_z: f32,
}

pub fn world_settings_export(file: &mut (impl Read + Seek), package_path: &str) -> Option<WorldSettingsExport> {
    let world = package_relative(package_path)?.rsplit('/').next()?;
    let (package, header_end, size) = read_package_header(file)?;
    if package.summary.guid == [0; 16] {
        return None;
    }
    let outer = persistent_level(&package, world)?;
    let export = |id: PackageIndex| package.exports.get(usize::try_from(id.checked_sub(1)?).ok()?);
    let level = export(outer)?;
    let bytes = read_export(file, header_end, size, level)?;
    let body = package.read_body(&bytes, level.class, level.object_flags).ok()?;
    let actor = export(level_actors(body.native)?[0])?;
    let actor_name = package.name(actor.object_name);
    if actor.outer != outer || !identifier(&actor_name) {
        return None;
    }
    let import = |index: PackageIndex| {
        package
            .imports
            .get(usize::try_from(index.checked_neg()?.checked_sub(1)?).ok()?)
    };
    let class = import(actor.class)?;
    if package.name(class.class_name) != "Class" {
        return None;
    }
    let owner = import(class.outer)?;
    let class_package = package.name(owner.object_name);
    let class_name = package.name(class.object_name);
    if owner.outer != 0
        || package.name(owner.class_name) != "Package"
        || !class_package.strip_prefix("/Script/").is_some_and(identifier)
        || !identifier(&class_name)
    {
        return None;
    }
    let bytes = read_export(file, header_end, size, actor)?;
    let props = package.read_body(&bytes, actor.class, actor.object_flags).ok()?.props?;
    let float = |name: &str, default: f32| {
        let Some(prop) = props.props.iter().find(|p| package.name(p.name) == name) else {
            return Some(default);
        };
        match prop.value {
            crate::props::Value::F32(bits) if f32::from_bits(bits).is_finite() => Some(f32::from_bits(bits)),
            _ => None,
        }
    };
    Some(WorldSettingsExport {
        path: format!("{package_path}.{world}:PersistentLevel.{actor_name}"),
        class_path: format!("{class_package}.{class_name}"),
        package_guid: package.summary.guid,
        time_dilation: float("TimeDilation", 1.0)?,
        matinee_time_dilation: float("MatineeTimeDilation", 1.0)?,
        gravity_z: float("WorldGravityZ", 0.0)?,
    })
}

type PackageClasses = HashMap<String, Option<String>>;

#[derive(Default)]
pub struct LevelClasses {
    roots: Vec<PathBuf>,
    packages: HashMap<(String, [u8; 16]), Option<PackageClasses>>,
}

impl LevelClasses {
    pub fn new(content: &Path, supplement: Option<&Path>) -> Self {
        Self {
            roots: [
                Some(content.to_path_buf()),
                Some(content.with_file_name("SeekFreeContent")),
                supplement.map(Path::to_path_buf),
            ]
            .into_iter()
            .flatten()
            .collect(),
            packages: HashMap::new(),
        }
    }

    /// Require the package GUID sent with the static path and the exact world, level and export names.
    pub fn class_for(&mut self, full_path: &str, guid: [u8; 16]) -> Option<&str> {
        let (package, object) = full_path.split_once('.')?;
        let relative = package_relative(package)?;
        let package_name = relative.rsplit('/').next()?;
        let mut chain = object.split(['.', ':']);
        if !chain.next()?.eq_ignore_ascii_case(package_name) || !chain.next()?.eq_ignore_ascii_case("PersistentLevel") {
            return None;
        }
        let actor = chain.next()?;
        if !identifier(actor) || chain.next().is_some() || guid == [0; 16] || self.roots.is_empty() {
            return None;
        }
        let file = Path::new(relative).with_extension("umap");
        let actors = self
            .packages
            .entry((package.to_ascii_lowercase(), guid))
            .or_insert_with(|| {
                self.roots.iter().find_map(|root| {
                    let mut file = File::open(cooked_file(root, &file)?).ok()?;
                    let (package, _, _) = read_package_header(&mut file)?;
                    if package.summary.guid != guid {
                        return None;
                    }
                    let outer = persistent_level(&package, package_name)?;
                    let mut actors = HashMap::new();
                    for export in package.exports.iter().filter(|e| e.outer == outer && e.class != 0) {
                        let class = package.class_of(export);
                        let name = package.name(export.object_name).to_ascii_lowercase();
                        match actors.entry(name) {
                            Entry::Vacant(entry) => {
                                entry.insert(identifier(&class).then_some(class));
                            }
                            Entry::Occupied(mut entry) => {
                                entry.insert(None);
                            }
                        }
                    }
                    Some(actors)
                })
            });
        actors.as_ref()?.get(&actor.to_ascii_lowercase())?.as_deref()
    }
}
