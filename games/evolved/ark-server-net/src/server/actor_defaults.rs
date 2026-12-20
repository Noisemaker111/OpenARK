//! Sparse actor defaults from the isolated original server. The native
//! RepLayout is shared by many Blueprints, including mod classes with
//! different defaults. Only the complete archetype path identifies a CDO.
use crate::replayout::{DormantStructure, PropValue, RepLayout, RepState};
use std::collections::HashMap;

impl super::ReplicatedActor {
    pub(super) fn seed_replication_shadow(&self, layout: &RepLayout, shadow: &mut RepState) {
        if let Some(defaults) = &self.placed_defaults {
            shadow.values.clone_from(defaults);
        } else {
            self.initial_defaults.apply(layout, &mut shadow.values);
        }
    }

    /// Use the loaded game's measured default first. A cooked species
    /// chain also supports servers running without a native observation.
    pub fn seed_taming_eligibility(&mut self, cooked: bool) {
        self.initial_defaults.can_be_tamed.get_or_insert(cooked);
    }

    /// AActor::GatherCurrentMovement and APrimalDinoCharacter::ShouldReplicateRotPitch.
    /// The movement mode drives pitch independently of the AI's flight flag.
    pub fn dino_movement_precision(&self, movement: &mut crate::bitstream::RepMovement, flying: bool, swimming: bool) {
        let defaults = self.initial_defaults;
        movement.compressed_rotation = !defaults.rotation_hq.unwrap_or(false);
        movement.linear_velocity_hq = defaults.velocity_hq.unwrap_or(false);
        movement.compressed_rotation_pitch = flying || (swimming && defaults.pitch_swimming == Some(true));
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ActorDefaults {
    role: Option<u8>,
    remote_role: Option<u8>,
    pub(super) damage: Option<bool>,
    pub(super) movement: Option<bool>,
    foundation: Option<bool>,
    pub(super) prevent_uploading: Option<bool>,
    pub(super) can_be_tamed: Option<bool>,
    pub(super) rotation_hq: Option<bool>,
    pub(super) velocity_hq: Option<bool>,
    pub(super) pitch_swimming: Option<bool>,
    dormant: Option<bool>,
    requires_power: Option<bool>,
    allow_auto_activate: Option<bool>,
    seats: Option<i32>,
}

fn role(name: &str) -> Option<u8> {
    match name.rsplit("::").next()? {
        "ROLE_None" => Some(0),
        "ROLE_SimulatedProxy" => Some(1),
        "ROLE_AutonomousProxy" => Some(2),
        "ROLE_Authority" => Some(3),
        _ => None,
    }
}

impl ActorDefaults {
    pub(super) fn untameable_dino(self, class: &str) -> bool {
        matches!(class, "Dino_Character_BP_C" | "PrimalDinoCharacter") && self.can_be_tamed == Some(false)
    }

    pub(super) fn dormant_structure(self, class: &str) -> Option<DormantStructure> {
        (self.dormant == Some(true) && class.starts_with("PrimalStructure")).then_some(DormantStructure {
            requires_power: self.requires_power == Some(true),
            allow_auto_activate: self.allow_auto_activate == Some(true),
            // APrimalStructureSeating constructs one seat unless overridden.
            has_seats: self.seats.unwrap_or(1) > 0,
        })
    }

    pub(super) fn parse(text: &str) -> Result<HashMap<String, Self>, String> {
        let mut result = HashMap::<String, Self>::new();
        for (i, line) in text.lines().enumerate() {
            let invalid = || format!("invalid or duplicate actor default on line {}", i + 1);
            let mut cols = line.split('\t');
            let (Some(path), Some(field), Some(kind), Some(value), None) =
                (cols.next(), cols.next(), cols.next(), cols.next(), cols.next())
            else {
                return Err(invalid());
            };
            let path = path.to_ascii_lowercase();
            if !path.starts_with("/game/") || !path.contains(".default__") {
                return Err(invalid());
            }
            let row = result.entry(path).or_default();
            let duplicate = match (field, kind) {
                ("Role", "ByteProperty") => row.role.replace(role(value).ok_or_else(invalid)?).is_some(),
                ("RemoteRole", "ByteProperty") => row.remote_role.replace(role(value).ok_or_else(invalid)?).is_some(),
                ("bCanBeDamaged", "BoolProperty") => {
                    row.damage.replace(value.parse().map_err(|_| invalid())?).is_some()
                }
                ("bReplicateMovement", "BoolProperty") => {
                    row.movement.replace(value.parse().map_err(|_| invalid())?).is_some()
                }
                ("bIsFoundation", "BoolProperty") => {
                    row.foundation.replace(value.parse().map_err(|_| invalid())?).is_some()
                }
                ("bCanBeTamed", "BoolProperty") => row.can_be_tamed.replace(value.parse().map_err(|_| invalid())?).is_some(),
                ("bPreventUploading", "BoolProperty") => row
                    .prevent_uploading
                    .replace(value.parse().map_err(|_| invalid())?)
                    .is_some(),
                ("bReplicateRotationHighQuality", "BoolProperty") => {
                    row.rotation_hq.replace(value.parse().map_err(|_| invalid())?).is_some()
                }
                ("bReplicateVelocityHighQuality", "BoolProperty") => {
                    row.velocity_hq.replace(value.parse().map_err(|_| invalid())?).is_some()
                }
                ("bReplicatePitchWhileSwimming", "BoolProperty") => row
                    .pitch_swimming
                    .replace(value.parse().map_err(|_| invalid())?)
                    .is_some(),
                ("NetDormancy", "ByteProperty") => {
                    let dormant = match value.rsplit("::").next() {
                        Some("DORM_Never" | "DORM_Awake") => false,
                        Some("DORM_DormantAll" | "DORM_DormantPartial" | "DORM_Initial") => true,
                        _ => return Err(invalid()),
                    };
                    row.dormant.replace(dormant).is_some()
                }
                ("bActiveRequiresPower", "BoolProperty") => row
                    .requires_power
                    .replace(value.parse().map_err(|_| invalid())?)
                    .is_some(),
                ("bAllowAutoActivateWhenNoPower", "BoolProperty") => row
                    .allow_auto_activate
                    .replace(value.parse().map_err(|_| invalid())?)
                    .is_some(),
                ("NumSeats", "IntProperty") => row.seats.replace(value.parse().map_err(|_| invalid())?).is_some(),
                (
                    "Role"
                    | "RemoteRole"
                    | "bCanBeDamaged"
                    | "bReplicateMovement"
                    | "bIsFoundation"
                    | "bPreventUploading"
                    | "bCanBeTamed"
                    | "bReplicateRotationHighQuality"
                    | "bReplicateVelocityHighQuality"
                    | "bReplicatePitchWhileSwimming"
                    | "NetDormancy"
                    | "bActiveRequiresPower"
                    | "bAllowAutoActivateWhenNoPower"
                    | "NumSeats",
                    _,
                ) => {
                    return Err(invalid());
                }
                _ => continue, // Other observations require independent interpretation.
            };
            if duplicate {
                return Err(invalid());
            }
        }
        result.retain(|_, r| {
            r.role.is_some()
                || r.remote_role.is_some()
                || r.damage.is_some()
                || r.movement.is_some()
                || r.foundation.is_some()
                || r.prevent_uploading.is_some()
                || r.can_be_tamed.is_some()
                || r.rotation_hq.is_some()
                || r.velocity_hq.is_some()
                || r.pitch_swimming.is_some()
                || r.dormant.is_some()
        });
        if result.is_empty() {
            return Err("no supported actor defaults".into());
        }
        Ok(result)
    }

    pub(super) fn apply(self, layout: &RepLayout, values: &mut [PropValue]) {
        for (name, value) in [
            ("Role", self.role.map(PropValue::Byte)),
            ("RemoteRole", self.remote_role.map(PropValue::Byte)),
            ("bCanBeDamaged", self.damage.map(PropValue::Bool)),
            ("bReplicateMovement", self.movement.map(PropValue::Bool)),
            ("bIsFoundation", self.foundation.map(PropValue::Bool)),
        ] {
            if let Some(value) = value {
                layout.set_by_name(values, name, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::{BitReader, BitWriter};
    use crate::netguid::{NetGuidCache, PackageMapClient};
    use crate::replayout::{LifetimeCondition, PropType, RepState, ReplicationFlags};

    #[test]
    fn same_leaf_in_different_packages_and_bad_defaults() {
        let a = "/Game/One.Default__Wall_C\tbCanBeDamaged\tBoolProperty\ttrue\n";
        let b = "/Game/Mods/Two.Default__Wall_C\tbCanBeDamaged\tBoolProperty\tfalse\n";
        let rows = ActorDefaults::parse(&format!("{a}{b}")).unwrap();
        assert_eq!(rows["/game/one.default__wall_c"].damage, Some(true));
        assert_eq!(rows["/game/mods/two.default__wall_c"].damage, Some(false));
        assert!(ActorDefaults::parse(&a.repeat(2)).is_err());
        for bad in [
            "",
            "junk",
            &a.replace("true", "1"),
            &a.replace("BoolProperty", "StrProperty"),
        ] {
            assert!(ActorDefaults::parse(bad).is_err());
        }
    }

    #[test]
    fn tame_fields_require_eligible_class_without_changing_health_or_shadow() {
        use crate::stock_layouts::PRIMAL_DINO_CHARACTER;
        let path = "/Game/Mod.Default__Creature_C";
        let sample = |value: bool| ActorDefaults::parse(&format!("{path}\tbCanBeTamed\tBoolProperty\t{value}"))
            .unwrap()["/game/mod.default__creature_c"];
        let layout = PRIMAL_DINO_CHARACTER.build_rep_layout();
        let mut current = layout.default_values();
        let mut shadow = RepState::new(&layout);
        for (name,value) in [("ReplicatedCurrentHealth", 21.), ("RequiredTameAffinity", 875.), ("CurrentTameAffinity", 4.)] {
            assert!(layout.set_by_name(&mut current, name, PropValue::Float(value)));
        }
        let mut send = |class: ActorDefaults, initial| {
            let mut w = BitWriter::new();
            let mut cache = NetGuidCache::new();
            let flags = ReplicationFlags { net_initial: initial, untameable_dino: class.untameable_dino(&layout.class_name), ..Default::default() };
            let n = layout.send_properties(&mut w, &current, &mut shadow, flags, &mut PackageMapClient::new(), &cache).unwrap();
            if n == 0 { return vec![]; }
            let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
            layout.receive_properties(&mut r, &mut layout.default_values(), &mut PackageMapClient::new(), &mut cache)
                .unwrap().changed_properties
        };
        assert!(!ActorDefaults::default().untameable_dino("Dino_Character_BP_C"));
        assert!(!sample(false).untameable_dino("ShooterCharacter"));
        assert_eq!(send(sample(false), true), ["ReplicatedCurrentHealth"]);
        assert!(send(sample(false), false).is_empty());
        assert_eq!(send(sample(true), false), ["RequiredTameAffinity", "CurrentTameAffinity"]);
    }

    #[test]
    fn dormant_structure_scalars_obey_class_and_channel_conditions() {
        use crate::stock_layouts::{
            PRIMAL_STRUCTURE_BED, PRIMAL_STRUCTURE_ITEM_CONTAINER, PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE,
        };
        let inputs = "/Game/Test.Default__Chest_C\tNetDormancy\tByteProperty\tDORM_DormantAll";
        let defaults = ActorDefaults::parse(inputs).unwrap()["/game/test.default__chest_c"];
        let awake = ActorDefaults::parse(&inputs.replace("DORM_DormantAll", "DORM_Awake")).unwrap()["/game/test.default__chest_c"];
        let mut cache = NetGuidCache::new();
        let mut fields = |layout: &RepLayout, class: ActorDefaults, initial| {
            let mut w = BitWriter::new();
            let mut shadow = RepState::new(layout);
            let flags = ReplicationFlags {
                net_initial: initial,
                dormant_structure: class.dormant_structure(&layout.class_name),
                ..Default::default()
            };
            let mut values = layout.default_values();
            let count = layout
                .send_properties(
                    &mut w,
                    &values,
                    &mut shadow,
                    flags,
                    &mut PackageMapClient::new(),
                    &cache,
                )
                .unwrap();
            if count == 0 {
                return Vec::new();
            }
            let mut reader = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
            let update = layout
                .receive_properties(&mut reader, &mut values, &mut PackageMapClient::new(), &mut cache)
                .unwrap();
            assert_eq!(values, layout.default_values());
            update.changed_properties
        };
        let chest = PRIMAL_STRUCTURE_ITEM_CONTAINER.build_rep_layout();
        assert!(fields(&chest, awake, true).is_empty());
        assert!(
            fields(
                &PRIMAL_STRUCTURE_ITEM_CONTAINER_SUPPLY_CRATE.build_rep_layout(),
                awake,
                true
            )
            .is_empty()
        );
        assert_eq!(
            fields(&chest, defaults, true),
            ["ReplicatedHealth", "bIsLocked", "bIsPinLocked", "bHasFuel"]
        );
        assert_eq!(fields(&chest, defaults, false), ["ReplicatedHealth"]);
        let bed = PRIMAL_STRUCTURE_BED.build_rep_layout();
        let sent = fields(&bed, defaults, true);
        for name in [
            "SeatedCharacter",
            "LinkedPlayerID",
            "LinkedPlayerName",
            "BedName",
            "NextAllowedUseTime",
        ] {
            assert!(sent.iter().any(|n| n == name), "{name}");
        }
        let no_seats = ActorDefaults {
            seats: Some(0),
            ..defaults
        };
        assert!(!fields(&bed, no_seats, true).iter().any(|n| n == "SeatedCharacter"));
    }

    #[test]
    fn initial_shadow_sends_explicit_false_then_restores_default_for_each_viewer() {
        let mut b = RepLayout::builder("Pawn");
        b.add("Role", PropType::Byte, LifetimeCondition::None, None)
            .add("RemoteRole", PropType::Byte, LifetimeCondition::None, None)
            .add("bCanBeDamaged", PropType::Bool, LifetimeCondition::None, None);
        let layout = b.build();
        let defaults = ActorDefaults {
            role: Some(3),
            remote_role: Some(1),
            damage: Some(true),
            ..Default::default()
        };
        let mut cache = NetGuidCache::new();
        for owner in [true, false, true] {
            let mut shadow = RepState::new(&layout);
            defaults.apply(&layout, &mut shadow.values);
            let mut client = vec![PropValue::Byte(1), PropValue::Byte(3), PropValue::Bool(true)];
            for (initial, damage) in [(true, false), (false, true), (false, true)] {
                let live = [PropValue::Byte(3), PropValue::Byte(2), PropValue::Bool(damage)];
                let mut w = BitWriter::new();
                let flags = ReplicationFlags {
                    net_initial: initial,
                    net_owner: owner,
                    net_simulated: !owner,
                    ..Default::default()
                };
                let count = layout
                    .send_properties(&mut w, &live, &mut shadow, flags, &mut PackageMapClient::new(), &cache)
                    .unwrap();
                if count == 0 {
                    assert!(!initial && client[2] == PropValue::Bool(damage));
                    continue;
                }
                let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
                let update = layout
                    .receive_properties(&mut r, &mut client, &mut PackageMapClient::new(), &mut cache)
                    .unwrap();
                assert_eq!(client[2], PropValue::Bool(damage));
                assert_eq!(client[0], PropValue::Byte(if owner { 2 } else { 1 }));
                assert_eq!(client[1], PropValue::Byte(3));
                let fields = if initial && owner {
                    vec!["RemoteRole", "bCanBeDamaged"]
                } else {
                    vec!["bCanBeDamaged"]
                };
                assert_eq!(update.changed_properties, fields);
            }
        }
    }
}
