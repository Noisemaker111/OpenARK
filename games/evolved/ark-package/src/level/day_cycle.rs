//! Read the placed Matinee that drives the native day-cycle manager's CurrentTime.
use super::{level_actors, package_relative, persistent_level, read_export, read_package_header};
use crate::props::{Props, Tag, Value};
use crate::{Package, PackageIndex};
use std::io::{Read, Seek};

#[derive(Clone, Debug)]
pub struct DayCycleTrack {
    pub actor_name: String,
    pub length: f32,
    pub play_rate: f32,
    pub start_position: f32,
    pub dawn: f32,
    pub dusk: f32,
    pub world_cycle_scale: f32,
    pub world_day_scale: f32,
    pub world_night_scale: f32,
}

struct Fields<'a>(&'a Package, &'a Props);

impl<'a> Fields<'a> {
    fn get(&self, name: &str) -> Option<&'a crate::props::Prop> {
        self.1.props.iter().find(|p| self.0.name(p.name) == name)
    }

    fn value(&self, name: &str) -> Option<&'a Value> {
        Some(&self.get(name)?.value)
    }

    fn float(&self, name: &str, default: f32) -> Option<f32> {
        match self.value(name) {
            None => Some(default),
            Some(Value::F32(bits)) => {
                let value = f32::from_bits(*bits);
                value.is_finite().then_some(value)
            }
            _ => None,
        }
    }

    fn flag(&self, name: &str, default: bool) -> Option<bool> {
        match self.get(name).map(|p| &p.tag) {
            None => Some(default),
            Some(Tag::Bool(bit @ (0 | 1))) => Some(*bit != 0),
            _ => None,
        }
    }

    fn object(&self, name: &str) -> Option<PackageIndex> {
        match self.value(name)? {
            Value::Object(id) => Some(*id),
            _ => None,
        }
    }

    fn array(&self, name: &str) -> Option<&'a [Value]> {
        match self.value(name)? {
            Value::Array(values) => Some(values),
            _ => None,
        }
    }
}

fn one<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// Only a native manager bound to one looping, linear 24-hour track can use this clock.
/// Other curve shapes and Blueprint rate overrides require their own clock behavior.
pub fn day_cycle_track(file: &mut (impl Read + Seek), package_path: &str) -> Option<DayCycleTrack> {
    let name = package_relative(package_path)?.rsplit('/').next()?;
    let (package, header_end, file_size) = read_package_header(file)?;
    let outer = persistent_level(&package, name)?;
    let export = |id: PackageIndex| package.exports.get(usize::try_from(id.checked_sub(1)?).ok()?);
    let level = export(outer)?;
    let bytes = read_export(file, header_end, file_size, level)?;
    let level = package.read_body(&bytes, level.class, level.object_flags).ok()?;
    let actors = level_actors(level.native)?;
    let mut properties = |id| {
        let e = export(id)?;
        let bytes = read_export(file, header_end, file_size, e)?;
        package.read_body(&bytes, e.class, e.object_flags).ok()?.props
    };
    let native_class = |id: PackageIndex, module: &str, name: &str| {
        let import = |index: PackageIndex| {
            package
                .imports
                .get(usize::try_from(index.checked_neg()?.checked_sub(1)?).ok()?)
        };
        export(id).and_then(|e| import(e.class)).is_some_and(|c| {
            package.name(c.object_name) == name
                && import(c.outer).is_some_and(|p| p.outer == 0 && package.name(p.object_name) == module)
        })
    };
    let manager = one(actors.iter().copied().filter(|&id| {
        export(id).is_some_and(|e| e.outer == outer) && native_class(id, "/Script/ShooterGame", "DayCycleManager")
    }))?;
    let day_props = properties(manager)?;
    let day = Fields(&package, &day_props);
    let daylight_length = day.float("DayTimeLengthMultiplier", 1.0)?;
    if daylight_length <= 0.0 {
        return None;
    }
    let world_props = properties(actors[0])?;
    let world = Fields(&package, &world_props);

    one(actors.iter().copied().filter_map(|id| {
        if export(id)?.outer != outer || !native_class(id, "/Script/Engine", "MatineeActor") {
            return None;
        }
        let matinee_props = properties(id)?;
        let matinee = Fields(&package, &matinee_props);
        if !matinee.flag("bUseGameStatePlayRate", false)?
            || !matinee.flag("bPlayOnLevelLoad", false)?
            || !matinee.flag("bLooping", false)?
            || !matinee.flag("bDedicatedServerUpdateInterpolations", true)?
            || matinee.flag("bClientSideOnly", false)?
        {
            return None;
        }
        let group = one(matinee.array("GroupActorInfos")?.iter().filter_map(|info| {
            let Value::Struct(info) = info else { return None };
            let info = Fields(&package, info);
            let Value::Name(name) = info.value("ObjectName")? else {
                return None;
            };
            info.array("Actors")?.contains(&Value::Object(manager)).then_some(*name)
        }))?;
        let data_props = properties(matinee.object("MatineeData")?)?;
        let data = Fields(&package, &data_props);
        let group_id = one(data.array("InterpGroups")?.iter().filter_map(|value| {
            let Value::Object(id) = value else { return None };
            (export(*id)?.object_name == group).then_some(*id)
        }))?;
        let group_props = properties(group_id)?;
        let tracks = Fields(&package, &group_props).array("InterpTracks")?;
        let clock = one(tracks.iter().filter_map(|value| {
            let Value::Object(id) = value else { return None };
            if !native_class(*id, "/Script/Engine", "InterpTrackFloatProp") {
                return None;
            }
            let track = properties(*id)?;
            let Value::Name(property) = Fields(&package, &track).value("PropertyName")? else {
                return None;
            };
            (package.name(*property) == "CurrentTime").then_some(track)
        }))?;
        let Value::Struct(curve) = Fields(&package, &clock).value("FloatTrack")? else {
            return None;
        };
        let [Value::Struct(start), Value::Struct(end)] = Fields(&package, curve).array("Points")? else {
            return None;
        };
        let start = Fields(&package, start);
        let end = Fields(&package, end);
        let Value::Enum(mode) = start.value("InterpMode")? else {
            return None;
        };
        let length = data.float("InterpLength", 0.0)?;
        if package.name(*mode) != "CIM_Linear"
            || length <= 0.0
            || start.float("InVal", 0.0)? != 0.0
            || start.float("OutVal", 0.0)? != 0.0
            || end.float("InVal", 0.0)? != length
            || end.float("OutVal", 0.0)? != 86_400.0
        {
            return None;
        }
        let start_position = if matinee.flag("bForceStartPos", false)? {
            matinee.float("ForceStartPosition", 0.0)?
        } else {
            matinee.float("InterpPosition", -1.0)?.max(0.0)
        };
        Some(DayCycleTrack {
            actor_name: package.name(export(id)?.object_name),
            length,
            play_rate: matinee.float("PlayRate", 1.0)?,
            start_position,
            // ADayCycleManager::ADayCycleManager, then IsDaytime.
            dawn: day.float("DayTimeStart", 18_900.0)? / daylight_length,
            dusk: day.float("DayTimeEnd", 73_440.0)? * daylight_length,
            world_cycle_scale: world.float("DayCycleSpeedScale", 1.0)?,
            world_day_scale: world.float("DayTimeSpeedScale", 1.0)?,
            world_night_scale: world.float("NightTimeSpeedScale", 1.0)?,
        })
    }))
}
