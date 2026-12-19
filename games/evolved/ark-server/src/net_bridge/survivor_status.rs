//! Pawn vitals live on the actor. The player status component has separate
//! owner and public arrays. Keep the two paths distinct, including zeroes.
use ark_gameplay::status::{CharacterStatus, Stat};
use ark_server_net::{netguid::NetworkGuid, replayout::PropValue, server::DedicatedNetServer};

pub(super) fn vitals(net: &mut DedicatedNetServer, pawn: NetworkGuid, status: &CharacterStatus, weight: f32) {
    for (field, value) in [
        ("ReplicatedCurrentHealth", status.current_values[Stat::Health.index()]),
        ("ReplicatedMaxHealth", status.max_values[Stat::Health.index()]),
        (
            "ReplicatedCurrentTorpor",
            status.current_values[Stat::Torpidity.index()],
        ),
        ("ReplicatedMaxTorpor", status.max_values[Stat::Torpidity.index()]),
        ("ReplicatedWeight", weight.max(0.0)),
    ] {
        net.set_actor_property(pawn, field, PropValue::Float(value));
    }
}

#[derive(Clone, Copy)]
pub(super) enum SurvivorView {
    Connected { carried_weight: f32 },
    Sleeping,
}

pub(super) fn stats(
    net: &mut DedicatedNetServer,
    pawn: NetworkGuid,
    component: NetworkGuid,
    status: &CharacterStatus,
    view: SurvivorView,
) {
    const MAX_NAMES: [&str; 12] = [
        "MaxStatusValues",
        "MaxStatusValues[1]",
        "MaxStatusValues[2]",
        "MaxStatusValues[3]",
        "MaxStatusValues[4]",
        "MaxStatusValues[5]",
        "MaxStatusValues[6]",
        "MaxStatusValues[7]",
        "MaxStatusValues[8]",
        "MaxStatusValues[9]",
        "MaxStatusValues[10]",
        "MaxStatusValues[11]",
    ];
    const GLOBAL_MAX_NAMES: [&str; 12] = [
        "ReplicatedGlobalMaxStatusValues",
        "ReplicatedGlobalMaxStatusValues[1]",
        "ReplicatedGlobalMaxStatusValues[2]",
        "ReplicatedGlobalMaxStatusValues[3]",
        "ReplicatedGlobalMaxStatusValues[4]",
        "ReplicatedGlobalMaxStatusValues[5]",
        "ReplicatedGlobalMaxStatusValues[6]",
        "ReplicatedGlobalMaxStatusValues[7]",
        "ReplicatedGlobalMaxStatusValues[8]",
        "ReplicatedGlobalMaxStatusValues[9]",
        "ReplicatedGlobalMaxStatusValues[10]",
        "ReplicatedGlobalMaxStatusValues[11]",
    ];
    const BASE_MAX_NAMES: [&str; 12] = [
        "ReplicatedBaseLevelMaxStatusValues",
        "ReplicatedBaseLevelMaxStatusValues[1]",
        "ReplicatedBaseLevelMaxStatusValues[2]",
        "ReplicatedBaseLevelMaxStatusValues[3]",
        "ReplicatedBaseLevelMaxStatusValues[4]",
        "ReplicatedBaseLevelMaxStatusValues[5]",
        "ReplicatedBaseLevelMaxStatusValues[6]",
        "ReplicatedBaseLevelMaxStatusValues[7]",
        "ReplicatedBaseLevelMaxStatusValues[8]",
        "ReplicatedBaseLevelMaxStatusValues[9]",
        "ReplicatedBaseLevelMaxStatusValues[10]",
        "ReplicatedBaseLevelMaxStatusValues[11]",
    ];
    const CUR_NAMES: [&str; 12] = [
        "ReplicatedCurrentStatusValues",
        "ReplicatedCurrentStatusValues[1]",
        "ReplicatedCurrentStatusValues[2]",
        "ReplicatedCurrentStatusValues[3]",
        "ReplicatedCurrentStatusValues[4]",
        "ReplicatedCurrentStatusValues[5]",
        "ReplicatedCurrentStatusValues[6]",
        "ReplicatedCurrentStatusValues[7]",
        "ReplicatedCurrentStatusValues[8]",
        "ReplicatedCurrentStatusValues[9]",
        "ReplicatedCurrentStatusValues[10]",
        "ReplicatedCurrentStatusValues[11]",
    ];
    const GLOBAL_CUR_NAMES: [&str; 12] = [
        "ReplicatedGlobalCurrentStatusValues",
        "ReplicatedGlobalCurrentStatusValues[1]",
        "ReplicatedGlobalCurrentStatusValues[2]",
        "ReplicatedGlobalCurrentStatusValues[3]",
        "ReplicatedGlobalCurrentStatusValues[4]",
        "ReplicatedGlobalCurrentStatusValues[5]",
        "ReplicatedGlobalCurrentStatusValues[6]",
        "ReplicatedGlobalCurrentStatusValues[7]",
        "ReplicatedGlobalCurrentStatusValues[8]",
        "ReplicatedGlobalCurrentStatusValues[9]",
        "ReplicatedGlobalCurrentStatusValues[10]",
        "ReplicatedGlobalCurrentStatusValues[11]",
    ];
    // UPrimalCharacterStatusComponent::ServerSyncReplicatedValues, 0x14057b544.
    // Refresh global copies while unconscious. Waking leaves the previous
    // copies intact. The component layout separately selects the recipient.
    let refresh_globals = matches!(view, SurvivorView::Sleeping)
        || status.flags.unconscious
        || net.actors.get(&pawn).is_some_and(|actor| {
            let layout = &net.layouts[&actor.class_name];
            ["bIsSleeping", "bIsDead"]
                .iter()
                .any(|name| layout.get_by_name(&actor.properties, name) == Some(&PropValue::Bool(true)))
        });
    for (idx, &max) in status.max_values.iter().enumerate() {
        let current = match view {
            SurvivorView::Connected { carried_weight } if idx == Stat::Weight.index() => carried_weight.max(0.0),
            _ => status.current_values[idx],
        };
        net.set_subobject_property(pawn, component, MAX_NAMES[idx], PropValue::Float(max));
        net.set_subobject_property(
            pawn,
            component,
            BASE_MAX_NAMES[idx],
            PropValue::Float(status.base_level_max_values[idx]),
        );
        net.set_subobject_property(pawn, component, CUR_NAMES[idx], PropValue::Float(current));
        if refresh_globals {
            net.set_subobject_property(pawn, component, GLOBAL_MAX_NAMES[idx], PropValue::Float(max));
            net.set_subobject_property(pawn, component, GLOBAL_CUR_NAMES[idx], PropValue::Float(current));
        }
    }
}
