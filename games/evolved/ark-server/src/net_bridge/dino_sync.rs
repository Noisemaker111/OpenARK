use super::*;

impl NetworkRuntime {
    /// MountedMoveState owns velocity and packed mode just as it owns
    /// control rotation. A ridden animal can still have a stale AI controller.
    pub(super) fn sync_dino_movement(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        guid: NetworkGuid,
        loc: [f32; 6],
        riders: &HashMap<ObjectId, Option<&crate::mounted_movement::MountedMoveState>>,
    ) {
        use ark_movement::types::MovementMode;
        let ai = gameplay.active_dinos.get(&id);
        let (velocity, mode, flying, desired) = match riders.get(&id) {
            Some(Some(rider)) => {
                let movement = &rider.movement;
                let v = movement.velocity;
                let r = movement.rotation;
                (
                    [v.x, v.y, v.z],
                    movement.movement_mode.pack_network(movement.custom_movement_mode),
                    rider.is_flyer && movement.movement_mode == MovementMode::Flying,
                    Some(NetRotator { pitch: r.pitch, yaw: r.yaw, roll: r.roll }),
                )
            }
            rider => {
                let flying = world.objects().get_bool(id, world.names(), "bIsFlying").unwrap_or(false);
                let swimming = ai.is_some_and(|a| matches!(a.config.habitat,
                    ark_ai::dino_ai::DinoHabitat::Water { surface_z, .. } if loc[2] < surface_z));
                let mode = if flying {
                    MovementMode::Flying
                } else {
                    let class = world.objects().class_of(id).map(|c| world.names().resolve(c));
                    let species = class.as_deref().and_then(|c| gameplay.world_cdos.cached_species(c));
                    // UpdateSwimmingState (004ebe3f) applies the character's submerged
                    // mode (native Swimming, 004b62ff) even when CharMoveComp defaults
                    // to Walking in water. Preserve aquatic AI and rider authority.
                    if !swimming && rider.is_none()
                        && let Some(s) = species.filter(|s| s.is_amphibious && !s.is_water_dino)
                        && let Some(&profile) = self.swim_profiles.get(&ark_package::item_cdo::class_stem(&s.species_class))
                        && self.water_volumes.submerged([loc[0], loc[1], loc[2]], profile)
                    {
                        MovementMode::Swimming
                    } else {
                        species.map(|s| s.default_movement_mode(swimming))
                            .unwrap_or(if swimming { MovementMode::Swimming } else { MovementMode::Walking })
                    }
                };
                // Do not substitute an AI goal or the actor yaw while rider state initializes.
                let ai = ai.filter(|_| rider.is_none());
                let velocity = ai.map(|a| [a.velocity.x, a.velocity.y, a.velocity.z]).unwrap_or_default();
                let desired = ai.and_then(|a| a.desired_forward).map(|f| NetRotator {
                    pitch: f.z.atan2(f.length_2d()).to_degrees(),
                    yaw: f.y.atan2(f.x).to_degrees(),
                    roll: 0.0,
                });
                (velocity, mode.pack_network(0), flying, desired)
            }
        };
        self.udp.net.set_actor_property(guid, "ReplicatedMovementMode", PropValue::Byte(mode));
        self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], velocity, [loc[3], loc[4], loc[5]]);
        self.udp.net.set_actor_property(guid, "bIsFlying", PropValue::Bool(flying));
        if let Some(desired) = desired {
            self.udp.net.set_actor_property(
                guid,
                "LastMovementDesiredRotation",
                PropValue::Rotator(desired),
            );
        }
    }

    /// Applies live `DinoWireState` properties to one replicated dino actor and returns the
    /// resolved state so callers can also hydrate its status subobject.
    pub(super) fn sync_dino_live_props(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        guid: NetworkGuid,
        found_status: Option<&(ObjectId, String, String)>,
    ) -> DinoWireState {
        let state = resolve_dino_wire_state(world, gameplay, id, found_status);
        // GetLifetimeReplicatedProps 00622cee gates SaddleItemClass and
        // PassengerPerSeat on bSupportsPassengerSeats, regardless of rider.
        let saddle = if state.supports_passenger_seats {
            gameplay.dino_saddles.get(&id).or_else(|| {
                gameplay.inventories.get(&id)?.equipped.iter()
                    .find(|item| name_has_token(&item.class_name, "saddle"))
                    .map(|item| &item.class_name)
            }).and_then(|class| self.resolve_blueprint_class_guid(class))
        } else {
            None
        };
        let net = &mut self.udp.net;
        // Stock references a controller even though it never opens its own
        // channel. Keep that identity across relevancy changes. Possession
        // owns Controller while mounted, even if the AI is still allocated.
        if net.actors.get(&guid).is_some_and(|a| a.meta.owner_connection.is_none()) {
            let controller = if !state.is_dead && gameplay.active_dinos.contains_key(&id) {
                *self.ai_controller_guids.entry(id)
                    .or_insert_with(|| net.guid_cache.reserve_dynamic_reference())
            } else {
                self.ai_controller_guids.remove(&id);
                NetworkGuid::INVALID
            };
            net.set_actor_property(guid, "Controller", PropValue::Object(controller));
        }
        net.set_actor_property(guid, "SaddleItemClass", PropValue::Object(saddle.unwrap_or(NetworkGuid::INVALID)));
        net.set_actor_property(guid, "bIsSleeping", PropValue::Bool(state.is_sleeping));
        net.set_actor_property(guid, "bIsDead", PropValue::Bool(state.is_dead));
        net.set_actor_property(
            guid,
            "ReplicatedCurrentHealth",
            PropValue::Float(state.current_health),
        );
        net.set_actor_property(
            guid,
            "ReplicatedMaxHealth",
            PropValue::Float(state.max_health),
        );
        net.set_actor_property(
            guid,
            "ReplicatedCurrentTorpor",
            PropValue::Float(state.current_torpor),
        );
        net.set_actor_property(
            guid,
            "ReplicatedMaxTorpor",
            PropValue::Float(state.max_torpor),
        );
        net.set_actor_property(
            guid,
            "TargetingTeam",
            PropValue::Int32(state.targeting_team),
        );
        if state.is_tamed {
            if let Some(ts) = &state.tamer_string {
                net.set_actor_property(guid, "TamerString", PropValue::Str(ts.clone()));
            }
            if let Some(tn) = &state.tamed_name {
                net.set_actor_property(guid, "TamedName", PropValue::Str(tn.clone()));
            }
            if let Some(on) = &state.owning_player_name {
                net.set_actor_property(guid, "OwningPlayerName", PropValue::Str(on.clone()));
            }
            if let Some(tr) = &state.tribe_name {
                net.set_actor_property(guid, "TribeName", PropValue::Str(tr.clone()));
            }
        }
        // An ordinary tame still has to satisfy the saddle requirement.
        net.set_actor_property(
            guid,
            "bCheatForceTameRide",
            PropValue::Bool(state.cheat_force_tame_ride),
        );
        state
    }

    // UPrimalCharacterStatusComponent::UpdateInventoryWeight. Tame inventory
    // blueprints use the owner's stat. A saved override takes precedence.
    pub(super) fn sync_dino_inventory_weight(
        &mut self,
        world: &World,
        id: ObjectId,
        guid: NetworkGuid,
        found_status: Option<&(ObjectId, String, String)>,
        state: &DinoWireState,
    ) {
        let Some(status) = state.status.as_ref() else { return };
        let Some(&inv) = self.world_to_inv_guid.get(&id) else { return };
        let Some(&owner) = self.inv_guid_to_world.get(&inv) else { return };
        let store = world.objects();
        let names = world.names();
        let use_status = store.get_bool(owner, names, "bMaxInventoryWeightUseCharacterStatus").unwrap_or_else(|| {
            state.is_tamed && store.class_of(owner).is_some_and(|class|
                names.resolve(class).starts_with("DinoTamedInventoryComponent_"))
        });
        if !use_status { return; }
        let weight = if status.infinite_weight {
            999_999.0
        } else {
            let minimum = found_status.and_then(|(sid, _, _)| store.get_f32(*sid, names, "MinInventoryWeight"))
                .unwrap_or(0.5);
            let growth = if store.get_bool(id, names, "bIsBaby") == Some(true) {
                store.get_f32(id, names, "BabyAge").unwrap_or(0.0)
            } else {
                1.0
            };
            (status.max_values[ark_gameplay::status::Stat::Weight.index()] * growth).max(minimum)
        };
        self.udp.net.set_subobject_property(guid, inv, "MaxInventoryWeight", PropValue::Float(weight));
    }

    /// Ensures `guid` carries its `PrimalCharacterStatusComponent` subobject and hydrates
    /// it from the live `CharacterStatus`. Called for every synced dino on spawn and on
    /// every update pass. Wild creatures send their level. Global arrays
    /// are conditional on the status component's replication settings.
    pub(super) fn sync_dino_status_subobject_for_actor(
        &mut self,
        id: ObjectId,
        guid: NetworkGuid,
        cls_name: &str,
        found_status: Option<&(ObjectId, String, String)>,
        state: &DinoWireState,
    ) {
        let existing = self
            .world_to_status_guid
            .get(&id)
            .copied()
            .filter(|&status_guid| {
                self.udp.net.actors.get(&guid).is_some_and(|actor| {
                    actor
                        .subobjects
                        .iter()
                        .any(|sub| sub.guid == status_guid)
                })
            });
        let status_guid = match existing {
            Some(status_guid) => status_guid,
            None => {
                let (status_name, status_class_guid, stably_named) = match found_status {
                    Some((_, subobj_name, status_cls)) => {
                        let cls_guid = self
                            .resolve_blueprint_class_guid(status_cls)
                            .unwrap_or(self.stock_guids.status_component_class);
                        // Always trust the real `.ark` save's actual status subobject leaf name
                        // first (e.g. `Salmon_Character_BP_C` uses `DinoCharacterStatus_BP_C1`,
                        // NOT `DinoCharacterStatus_BP_Salmon_C1`); only fall back to the static
                        // table when the save name is empty.
                        let name = if !subobj_name.is_empty() {
                            subobj_name.clone()
                        } else {
                            stock_dino_status_subobject_name(cls_name)
                                .unwrap_or("MyCharacterStatusComponent")
                                .to_string()
                        };
                        let stably = is_stably_named_inventory_subobject(&name);
                        (name, cls_guid, stably)
                    }
                    None => {
                        let name = stock_dino_status_subobject_name(cls_name)
                            .map(str::to_string)
                            .unwrap_or_else(|| "MyCharacterStatusComponent".to_string());
                        let stably = is_stably_named_inventory_subobject(&name);
                        (name, self.stock_guids.status_component_class, stably)
                    }
                };
                match self.udp.net.attach_subobject(
                    guid,
                    "PrimalCharacterStatusComponent",
                    status_class_guid,
                    &status_name,
                    stably_named,
                ) {
                    Ok(status_guid) => {
                        self.world_to_status_guid.insert(id, status_guid);
                        status_guid
                    }
                    Err(_) => return,
                }
            }
        };
        if let Some(st) = &state.status {
            sync_dino_status_subobject(&mut self.udp.net, guid, status_guid, st, state);
        } else {
            self.udp.net.set_subobject_property(
                guid, status_guid, "BaseCharacterLevel", PropValue::Int32(1),
            );
        }
    }
}
