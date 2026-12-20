use super::*;

impl NetworkRuntime {
    pub fn sync_player_tribe(
        &mut self,
        connection_id: u32,
        tribe_id: i32,
        tribe_name: &str,
        owner_player_data_id: u32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        self.udp.net.set_actor_property(
            g.player_controller,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyPlayerDataStruct.TribeId",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.TribeName",
            PropValue::Str(tribe_name.to_string()),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.TribeId",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.OwnerPlayerDataID",
            PropValue::UInt32(owner_player_data_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.bSetGovernment",
            PropValue::Bool(!tribe_name.is_empty()),
        );
        self.udp.net.set_actor_property(
            g.character,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.character,
            "TribeName",
            PropValue::Str(tribe_name.to_string()),
        );
    }

    /// Replicates mounting `connection_id` onto `dino_guid`: sets `APrimalDinoCharacter::Rider`,
    /// `Owner`, `Controller`, `RemoteRole = AutonomousProxy` (downgraded to `SimulatedProxy` for
    /// non-owners), and `AShooterCharacter::MountedDino` + `AttachmentReplication.AttachParent`.
    pub fn apply_dino_mount(&mut self, connection_id: u32, dino_guid: NetworkGuid, now_secs: f64) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        if let Some(dino) = self.udp.net.actors.get_mut(&dino_guid) {
            dino.meta.owner_connection = Some(connection_id);
        }
        if let Some(&world_id) = self.net_guid_to_world.get(&dino_guid)
            && !self.world_to_move_guid.contains_key(&world_id)
            && let Ok(move_guid) = self.udp.net.attach_subobject(
                dino_guid,
                "CharacterMovementComponent",
                self.stock_guids.movement_component_class,
                "CharMoveComp",
                true,
            )
        {
            self.udp.net.set_subobject_property(
                dino_guid,
                move_guid,
                "bIsActive",
                PropValue::Bool(true),
            );
            self.udp.net.set_subobject_property(
                dino_guid,
                move_guid,
                "bReplicates",
                PropValue::Bool(true),
            );
            self.world_to_move_guid.insert(world_id, move_guid);
        }
        self.udp
            .net
            .set_actor_property(dino_guid, "Owner", PropValue::Object(g.player_controller));
        self.udp
            .net
            .set_actor_property(dino_guid, "Controller", PropValue::Object(g.player_controller));
        self.udp
            .net
            .set_actor_property(dino_guid, "PlayerState", PropValue::Object(g.player_state));
        self.udp
            .net
            .set_actor_property(dino_guid, "RemoteRole", PropValue::Byte(2));
        self.udp
            .net
            .set_actor_property(dino_guid, "Rider", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(dino_guid, "bHasPlayerController", PropValue::Bool(true));

        self.udp
            .net
            .set_actor_property(g.character, "MountedDino", PropValue::Object(dino_guid));
        self.udp.net.set_actor_property(
            g.character,
            "AttachmentReplication.AttachParent",
            PropValue::Object(dino_guid),
        );
        // Transfer PlayerController possession & view target onto the ridden dino so
        // WASD/jump/attack drive the dino immediately (mirrored by `apply_dino_dismount`).
        self.udp
            .net
            .set_actor_property(g.player_controller, "Pawn", PropValue::Object(dino_guid));
        let default_transition = PropValue::Struct(vec![
            PropValue::Float(0.0),
            PropValue::Byte(0),
            PropValue::Float(0.0),
            PropValue::Bool(false),
        ]);
        // Replicate the possession state (dino Controller/Owner/RemoteRole/
        // Rider, character MountedDino/AttachParent, PC Pawn) BEFORE the
        // ClientRestart RPC: the client possesses the dino as a simulated
        // proxy when Restart arrives first, and its movement component then
        // never sends ServerMove (rotation-only moves, frozen mount — live
        // proof Dec 18 on the save's Pteranodon, level 232).
        for guid in [dino_guid, g.character, g.player_controller] {
            let _ = self
                .udp
                .net
                .replicate_actor_for_client(connection_id, guid, now_secs);
        }
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetViewTarget",
            &[PropValue::Object(dino_guid), default_transition],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientRestart",
            &[PropValue::Object(dino_guid)],
        );
    }

    /// Immediately updates a replicated dino's live properties (`Health`, `Torpor`,
    /// `bIsSleeping`, `bIsDead`, `TargetingTeam`, `TameProgress`, and status subobject)
    /// and replicates them to all joined clients on this tick.
    pub fn sync_dino_state_immediate(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        tame_progress: Option<f32>,
        now_secs: f64,
    ) {
        let Some(&guid) = self.world_to_net_guid.get(&id) else {
            return;
        };
        let found_status = find_actor_status_subobject(world, id);
        let wire_state = self.sync_dino_live_props(world, gameplay, id, guid, found_status.as_ref());
        if let Some(tp) = tame_progress {
            let req = 100.0f32;
            self.udp
                .net
                .set_actor_property(guid, "RequiredTameAffinity", PropValue::Float(req));
            self.udp.net.set_actor_property(
                guid,
                "CurrentTameAffinity",
                PropValue::Float(tp.clamp(0.0, 1.0) * req),
            );
        }
        let cls_name = world
            .objects()
            .class_of(id)
            .map(|r| world.names().resolve(r))
            .unwrap_or_default();
        self.sync_dino_status_subobject_for_actor(
            id,
            guid,
            &cls_name,
            found_status.as_ref(),
            &wire_state,
        );
        self.sync_dino_inventory_weight(world, id, guid, found_status.as_ref(), &wire_state);
        let cids: Vec<u32> = self.player_guids.keys().copied().collect();
        for cid in cids {
            let _ = self.udp.net.replicate_actor_for_client(cid, guid, now_secs);
        }
    }

    /// Replicates dismounting `connection_id` from `dino_guid`.
    pub fn apply_dino_dismount(&mut self, connection_id: u32, dino_guid: NetworkGuid) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        if let Some(dino) = self.udp.net.actors.get_mut(&dino_guid) {
            dino.meta.owner_connection = None;
        }
        self.udp
            .net
            .set_actor_property(dino_guid, "Owner", PropValue::Object(NetworkGuid::INVALID));
        let ai = self.net_guid_to_world.get(&dino_guid)
            .and_then(|id| self.ai_controller_guids.get(id)).copied().unwrap_or(NetworkGuid::INVALID);
        self.udp.net.set_actor_property(dino_guid, "Controller", PropValue::Object(ai));
        self.udp
            .net
            .set_actor_property(dino_guid, "PlayerState", PropValue::Object(NetworkGuid::INVALID));
        self.udp
            .net
            .set_actor_property(dino_guid, "RemoteRole", PropValue::Byte(1));
        self.udp
            .net
            .set_actor_property(dino_guid, "Rider", PropValue::Object(NetworkGuid::INVALID));
        self.udp
            .net
            .set_actor_property(dino_guid, "bHasPlayerController", PropValue::Bool(false));

        self.udp.net.set_actor_property(
            g.character,
            "MountedDino",
            PropValue::Object(NetworkGuid::INVALID),
        );
        self.udp.net.set_actor_property(
            g.character,
            "AttachmentReplication.AttachParent",
            PropValue::Object(NetworkGuid::INVALID),
        );
        // Restore possession & first-person camera onto the survivor pawn so the client
        // does not stay locked viewing the dismounted dino.
        self.udp
            .net
            .set_actor_property(g.player_controller, "Pawn", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(g.character, "Controller", PropValue::Object(g.player_controller));
        let default_transition = PropValue::Struct(vec![
            PropValue::Float(0.0),
            PropValue::Byte(0),
            PropValue::Float(0.0),
            PropValue::Bool(false),
        ]);
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetViewTarget",
            &[PropValue::Object(g.character), default_transition],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientRestart",
            &[PropValue::Object(g.character)],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetCameraMode",
            &[PropValue::Name(NetName::Dynamic {
                name: "FirstPerson".into(),
                number: 0,
            })],
        );
    }

    /// Replicates a player's live `AShooterPlayerState` engram + persistent-data fields:
    /// `EngramItemBlueprints` (resolved Blueprint class guids of `unlocked_engrams`),
    /// `TotalEngramPoints`/`FreeEngramPoints`, and the dynamic `MyPlayerDataStruct`
    /// fields (UniqueID, level/XP/engram totals, spawn day) — Stage 149-D.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_player_state(
        &mut self,
        connection_id: u32,
        player_data_id: u64,
        player_name: &str,
        steam_id: u64,
        extra_character_level: u16,
        experience_points: f32,
        total_engram_points: i32,
        free_engram_points: i32,
        unlocked_engrams: &[String],
        spawn_day: Option<(i32, f32)>,
        targeting_team: i32,
        is_female: bool,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let ps = g.player_state;
        let purchased = (total_engram_points - free_engram_points).max(0);
        // Resolve each unlocked engram's item Blueprint class guid for the wire array;
        // unresolvable classes (no cooked package reachable) are skipped, never faked.
        let engram_values: Vec<PropValue> = unlocked_engrams
            .iter()
            .filter_map(|cls| self.resolve_blueprint_class_guid(cls))
            .map(PropValue::Object)
            .collect();
        self.udp
            .net
            .set_actor_property(ps, "EngramItemBlueprints", PropValue::Array(engram_values));
        self.udp.net.set_actor_property(
            ps,
            "TotalEngramPoints",
            PropValue::Int32(total_engram_points.max(free_engram_points).max(0)),
        );
        self.udp.net.set_actor_property(
            ps,
            "FreeEngramPoints",
            PropValue::Int32(free_engram_points),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.UniqueID",
            PropValue::UniqueNetId(UniqueNetIdRepl::steam(steam_id)),
        );
        self.udp.net.set_actor_property(ps, "TargetingTeam", PropValue::Int32(targeting_team));
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerDataID",
            PropValue::UInt64(player_data_id.max(1)),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerName",
            PropValue::Str(player_name.to_string()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_ExtraCharacterLevel",
            PropValue::UInt16(extra_character_level),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_ExperiencePoints",
            PropValue::Float(experience_points),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerState_TotalEngramPoints",
            PropValue::Int32(total_engram_points.max(free_engram_points).max(0)),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerState_PurchasedEngramPoints",
            PropValue::Int32(purchased),
        );
        if let Some((spawn_day_number, spawn_day_time)) = spawn_day {
            self.udp.net.set_actor_property(
                ps,
                "MyPlayerDataStruct.SpawnDayNumber",
                PropValue::Int32(spawn_day_number),
            );
            self.udp.net.set_actor_property(
                ps,
                "MyPlayerDataStruct.SpawnDayTime",
                PropValue::Float(spawn_day_time),
            );
        }
        self.udp.net.set_actor_property(ps, "MyPlayerDataStruct.bFirstSpawned", PropValue::Bool(true));
        // Stock copies the whole profile struct (`MyPlayerDataStruct`); the client
        // CDO default is male, so only female survivors differ from archetype.
        if is_female {
            self.udp.net.set_actor_property(ps, "MyPlayerDataStruct.bIsFemale", PropValue::Bool(true));
        }
    }

    /// Replicates stock survivor identity, appearance (`BodyColors`, hair growth), thermal
    /// insulation (`Hypo/HyperCharacterInsulationValue`), `DefaultItemSlotClasses[0..10]`,
    /// highest level, admin flag, and full `.arktribe` member roster.
    pub fn sync_player_identity_and_insulation(
        &mut self,
        connection_id: u32,
        player: &crate::gameplay_world::LivePlayer,
        tribe: Option<&ark_mods_runtime::profiles::ArkTribe>,
        num_tribe_dinos: i32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let ps = g.player_state;
        let ch = g.character;
        let st = g.status_component;

        // Pawn identity & appearance
        self.udp.net.set_actor_property(ch, "PlayerName", PropValue::Str(player.character_name.clone()));
        self.udp.net.set_actor_property(ch, "PlatformProfileName", PropValue::Str(player.platform_profile_name.clone()));
        self.udp.net.set_actor_property(ch, "bIsServerAdmin", PropValue::Bool(true));
        self.udp.net.set_actor_property(
            ch,
            "PercentOfFullFacialHairGrowth",
            PropValue::Float(player.facial_hair_growth),
        );
        self.udp.net.set_actor_property(
            ch,
            "PercentOfFullHeadHairGrowth",
            PropValue::Float(player.head_hair_growth),
        );
        const COLOR_R: [&str; 3] = ["BodyColors.R", "BodyColors.R[1]", "BodyColors.R[2]"];
        const COLOR_G: [&str; 3] = ["BodyColors.G", "BodyColors.G[1]", "BodyColors.G[2]"];
        const COLOR_B: [&str; 3] = ["BodyColors.B", "BodyColors.B[1]", "BodyColors.B[2]"];
        const COLOR_A: [&str; 3] = ["BodyColors.A", "BodyColors.A[1]", "BodyColors.A[2]"];
        for i in 0..3 {
            let c = player.body_colors[i];
            self.udp.net.set_actor_property(ch, COLOR_R[i], PropValue::Float(c[0]));
            self.udp.net.set_actor_property(ch, COLOR_G[i], PropValue::Float(c[1]));
            self.udp.net.set_actor_property(ch, COLOR_B[i], PropValue::Float(c[2]));
            self.udp.net.set_actor_property(ch, COLOR_A[i], PropValue::Float(c[3]));
        }

        // Thermal insulation on PrimalCharacterStatusComponent
        self.udp.net.set_subobject_property(
            ch,
            st,
            "HypoCharacterInsulationValue",
            PropValue::Float(player.hypo_insulation),
        );
        self.udp.net.set_subobject_property(
            ch,
            st,
            "HyperCharacterInsulationValue",
            PropValue::Float(player.hyper_insulation),
        );

        // PlayerState identity, highest extra level, and DefaultItemSlotClasses[0..10]
        self.udp.net.set_actor_property(ps, "PlayerName", PropValue::Str(player.platform_profile_name.clone()));
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerName",
            PropValue::Str(player.platform_profile_name.clone()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerCharacterName",
            PropValue::Str(player.character_name.clone()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_HighestExtraCharacterLevel",
            PropValue::Int32(i32::from(player.status.extra_character_level)),
        );
        const SLOT_CLASS_FIELDS: [&str; 10] = [
            "DefaultItemSlotClasses",
            "DefaultItemSlotClasses[1]",
            "DefaultItemSlotClasses[2]",
            "DefaultItemSlotClasses[3]",
            "DefaultItemSlotClasses[4]",
            "DefaultItemSlotClasses[5]",
            "DefaultItemSlotClasses[6]",
            "DefaultItemSlotClasses[7]",
            "DefaultItemSlotClasses[8]",
            "DefaultItemSlotClasses[9]",
        ];
        for (idx, maybe_cls) in player.default_slot_classes.iter().enumerate() {
            if let Some(cls) = maybe_cls
                && let Some(guid) = self.resolve_blueprint_class_guid(cls)
            {
                self.udp
                    .net
                    .set_actor_property(ps, SLOT_CLASS_FIELDS[idx], PropValue::Object(guid));
            }
        }
        const SLOT_ENGRAM_FIELDS: [&str; 10] = [
            "DefaultItemSlotEngrams",
            "DefaultItemSlotEngrams[1]",
            "DefaultItemSlotEngrams[2]",
            "DefaultItemSlotEngrams[3]",
            "DefaultItemSlotEngrams[4]",
            "DefaultItemSlotEngrams[5]",
            "DefaultItemSlotEngrams[6]",
            "DefaultItemSlotEngrams[7]",
            "DefaultItemSlotEngrams[8]",
            "DefaultItemSlotEngrams[9]",
        ];
        for (idx, &flag) in player.default_slot_engrams.iter().enumerate() {
            if flag != 0 {
                self.udp
                    .net
                    .set_actor_property(ps, SLOT_ENGRAM_FIELDS[idx], PropValue::Byte(flag));
            }
        }

        // Full `.arktribe` roster on MyTribeData
        if let Some(t) = tribe {
            if let Some(name) = t.tribe_name() {
                self.udp.net.set_actor_property(ps, "MyTribeData.TribeName", PropValue::Str(name.clone()));
                self.udp.net.set_actor_property(ch, "TribeName", PropValue::Str(name));
            }
            if let Some(tid) = t.tribe_id() {
                self.udp.net.set_actor_property(ps, "MyTribeData.TribeId", PropValue::Int32(tid));
            }
            if let Some(owner_id) = t.owner_player_data_id() {
                self.udp.net.set_actor_property(ps, "MyTribeData.OwnerPlayerDataID", PropValue::UInt32(owner_id));
            }
            let names: Vec<PropValue> = t.members_player_names().into_iter().map(PropValue::Str).collect();
            if !names.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData", PropValue::Array(names));
            }
            let ids: Vec<PropValue> = t.members_player_data_ids().into_iter().map(PropValue::UInt32).collect();
            if !ids.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData_1", PropValue::Array(ids));
            }
            let admins: Vec<PropValue> = t.tribe_admins().into_iter().map(PropValue::UInt32).collect();
            if !admins.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData_4", PropValue::Array(admins));
            }
            self.udp.net.set_actor_property(
                ps,
                "MyTribeData.bSetGovernment",
                PropValue::Bool(t.set_government().unwrap_or(true)),
            );
            // Stock `AShooterPlayerState` tribe-join path copies the GameMode tribe
            // counter (`GetTribeData(tribeId)->NumTribeDinos`, decompile
            // `AShooterPlayerState.c:888`); CDO default 0, so send only when > 0.
            if num_tribe_dinos > 0 {
                self.udp.net.set_actor_property(ps, "MyTribeData.NumTribeDinos", PropValue::Int32(num_tribe_dinos));
            }
        }
        let now = self.udp.net.sim_time;
        if self.udp.net.is_actor_channel_open(connection_id, ps) {
            let _ = self.udp.net.replicate_actor_for_client(connection_id, ps, now);
        }
        if self.udp.net.is_actor_channel_open(connection_id, ch) {
            let _ = self.udp.net.replicate_actor_for_client(connection_id, ch, now);
        }
    }

    /// Synchronizes a player's live `UPrimalCharacterStatusComponent` values (all 12 stats,
    /// max/base/current, level, XP), pawn vitals and inventory capacity.
    pub fn sync_player_status(
        &mut self,
        connection_id: u32,
        status: &ark_gameplay::status::CharacterStatus,
        carried_weight: f32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let net = &mut self.udp.net;
        survivor_status::vitals(net, g.character, status, carried_weight);
        survivor_status::stats(net, g.character, g.status_component, status,
            survivor_status::SurvivorView::Connected { carried_weight });
        for (field, value) in [
            ("BaseCharacterLevel", PropValue::Int32(status.base_character_level)),
            ("ExtraCharacterLevel", PropValue::UInt16(status.extra_character_level)),
            ("ReplicatedExperiencePoints", PropValue::Float(status.experience_points)),
        ] {
            net.set_subobject_property(g.character, g.status_component, field, value);
        }
        net.set_subobject_property(
            g.character,
            g.inventory_component,
            "MaxInventoryWeight",
            PropValue::Float(status.max_values[ark_gameplay::status::Stat::Weight.index()].max(100.0)),
        );
    }
}
