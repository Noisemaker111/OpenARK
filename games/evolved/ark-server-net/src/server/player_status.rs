//! UPrimalPlayerStatusComponent::GetLifetimeReplicatedProps overrides the
//! inherited lifetime conditions, keeping the handles and wire class intact.
use crate::replayout::{LifetimeCondition, RepLayout};

pub(super) fn layout(base: &RepLayout) -> RepLayout {
    let mut player = base.clone();
    for prop in &mut player.properties {
        let field = prop.name.split('[').next().unwrap_or_default();
        prop.condition = match field {
            "MaxStatusValues"
            | "ReplicatedCurrentStatusValues"
            | "ReplicatedBaseLevelMaxStatusValues"
            | "HypoCharacterInsulationValue"
            | "HyperCharacterInsulationValue" => LifetimeCondition::AutonomousOnly,
            "ReplicatedGlobalMaxStatusValues" | "ReplicatedGlobalCurrentStatusValues" => {
                LifetimeCondition::SimulatedOnly
            }
            _ => continue,
        };
    }
    player
}

#[test]
fn player_viewer_conditions_preserve_the_shared_dino_layout() {
    use crate::replayout::ReplicationFlags;
    let base = crate::stock_layouts::PRIMAL_CHARACTER_STATUS_COMPONENT.build_rep_layout();
    let player = layout(&base);
    for simulated in [true, false] {
        let flags = ReplicationFlags {
            net_simulated: simulated,
            ..Default::default()
        };
        for (name, allowed) in [
            ("ReplicatedCurrentStatusValues[4]", !simulated),
            ("MaxStatusValues", !simulated),
            ("ReplicatedBaseLevelMaxStatusValues[7]", !simulated),
            ("HypoCharacterInsulationValue", !simulated),
            ("HyperCharacterInsulationValue", !simulated),
            ("ReplicatedGlobalCurrentStatusValues[7]", simulated),
            ("ReplicatedGlobalMaxStatusValues[11]", simulated),
        ] {
            let idx = base.property_index(name).unwrap();
            assert_eq!(player.properties[idx].condition.matches(flags), allowed, "{name}");
            assert_eq!(player.properties[idx].handle, base.properties[idx].handle);
        }
    }
    assert_eq!(
        base.properties[base.property_index("ReplicatedGlobalMaxStatusValues").unwrap()].condition,
        LifetimeCondition::None
    );
}
