use super::*;

impl NetworkRuntime {
    /// Resolves the cooked `WeaponTemplate` (`(package_path, weapon_class)`) for an item
    /// class: exact CDO inheritance walk first, then the canonical core starter
    /// tools/weapons fallback table (offline/unit-test runs with no content roots).
    pub fn resolve_weapon_template(&mut self, class_name: &str) -> Option<(String, String)> {
        self.item_cdos
            .weapon_template(class_name)
            .or_else(|| canonical_weapon_template(class_name))
    }

    pub(crate) fn projectile_weapon(&self, connection_id: u32) -> Option<NetworkGuid> {
        let guid = *self.player_weapon_guids.get(&connection_id)?;
        let actor = self.udp.net.actors.get(&guid)?;
        (actor.class_name == "ShooterWeapon_Projectile"
            && actor.meta.owner_connection == Some(connection_id)).then_some(guid)
    }

    /// Tears down `connection_id`'s live weapon actor (if any): removes it from
    /// `player_weapon_guids` and the replicated actor set, and clears
    /// `AShooterCharacter::CurrentWeapon` (handle 90) to invalid on the pawn.
    pub fn unequip_player_weapon(&mut self, connection_id: u32) {
        self.weapon_switches.remove(&connection_id);
        if let Some(weapon_guid) = self.player_weapon_guids.remove(&connection_id) {
            self.udp.net.retire_weapon(connection_id, weapon_guid);
        }
        if let Some(g) = self.player_guids.get(&connection_id).copied() {
            self.udp
                .net
                .set_actor_property(g.character, "CurrentWeapon", PropValue::Object(NetworkGuid::INVALID));
            let now = self.udp.net.sim_time;
            let _ = self.udp.net.replicate_actor_for_client(connection_id, g.character, now);
        }
    }

    // A replacement publishes one CurrentWeapon transition. Sending the result
    // of unequip first inserts a null between two valid references on the wire.
    fn publish_weapon(&mut self, connection_id: u32, character: NetworkGuid, weapon: NetworkGuid, now: f64) {
        self.weapon_switches.remove(&connection_id);
        let net = &mut self.udp.net;
        // The equipped actor carries the owning pawn's current targeting team.
        if let Some(pawn) = net.actors.get(&character)
            && let Some(layout) = net.layouts.get(&pawn.class_name)
            && let Some(PropValue::Int32(team)) = layout.get_by_name(&pawn.properties, "TargetingTeam")
        {
            net.set_actor_property(weapon, "TargetingTeam", PropValue::Int32(*team));
        }
        let _ = net.replicate_actor_for_client(connection_id, weapon, now);
        net.set_actor_property(character, "CurrentWeapon", PropValue::Object(weapon));
        let _ = net.replicate_actor_for_client(connection_id, character, now);
        if let Some(previous) = self.player_weapon_guids.insert(connection_id, weapon) {
            net.retire_weapon(connection_id, previous);
        }
    }

    /// Equips bare fists (`WeapFists_C`) as `connection_id`'s `CurrentWeapon`: spawns the
    /// stock `AShooterWeapon` fists actor owned by the pawn (no inventory item backs it,
    /// matching stock fresh-survivor spawn) and replicates weapon then pawn.
    pub fn equip_player_fists(&mut self, connection_id: u32, world_time: f64) -> Option<NetworkGuid> {
        let g = self.player_guids.get(&connection_id).copied()?;
        let weap_arch = self
            .udp
            .net
            .guid_cache
            .register_class_and_archetype(
                "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapFists",
                "WeapFists_C",
                Guid::ZERO,
            )
            .2;
        let (char_loc, char_rot) = self
            .udp
            .net
            .actors
            .get(&g.character)
            .map(|a| (a.meta.location, a.rotation))
            .unwrap_or((NetVec3::ZERO, NetRotator::ZERO));
        let weapon_guid = self
            .udp
            .net
            .spawn_actor(
                "ShooterWeapon",
                weap_arch,
                format!("WeapFists_C_{connection_id}"),
                char_loc,
                char_rot,
            )
            .ok()?;
        if let Some(a) = self.udp.net.actors.get_mut(&weapon_guid) {
            a.meta.owner_connection = Some(connection_id);
            a.meta.always_relevant = true;
            a.meta.net_priority = 7.2;
        }
        self.udp.net.set_actor_property(weapon_guid, "bHidden", PropValue::Bool(false));
        self.udp.net.set_actor_property(weapon_guid, "Role", PropValue::Byte(3));
        self.udp.net.set_actor_property(weapon_guid, "RemoteRole", PropValue::Byte(2));
        self.udp.net.set_actor_property(weapon_guid, "Owner", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "Instigator", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "MyPawn", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "bIsAccessoryActive", PropValue::Bool(false));
        self.udp.net.set_actor_property(
            weapon_guid,
            "bNetLoopedSimulatingWeaponFire",
            PropValue::Bool(false),
        );
        self.udp.net.set_actor_property(weapon_guid, "CurrentAmmo", PropValue::Int32(0));
        self.udp.net.set_actor_property(weapon_guid, "CurrentAmmoInClip", PropValue::Int32(0));
        self.publish_weapon(connection_id, g.character, weapon_guid, world_time);
        Some(weapon_guid)
    }

    /// Spawns the real `AShooterWeapon` actor for `item` in `connection_id`'s hands
    /// (matching stock `GivePrimalItemWeapon` + `SetOwningPawn`): registers the weapon
    /// Blueprint archetype, spawns a `"ShooterWeapon"` actor owned by the pawn with
    /// `MyPawn`/`Owner`/`Instigator` = the character and `AssociatedItemNetInfo` set,
    /// replicates it to the owner first, then sets `CurrentWeapon` (handle 90) on the
    /// pawn and replicates the pawn. Non-weapon items return `None` without touching
    /// any currently equipped weapon.
    pub fn equip_player_weapon(
        &mut self,
        connection_id: u32,
        item: &ark_gameplay::inventory::PrimalItem,
        world_time: f64,
    ) -> Option<NetworkGuid> {
        self.equip_player_weapon_with_ammo(connection_id, item, 0, world_time)
    }

    /// Same as [`Self::equip_player_weapon`], initializing `AShooterWeapon::CurrentAmmo` to
    /// `reserve_ammo` (from the survivor's carried ammo stacks) so ranged weapons render
    /// `clip/reserve` accurately and never trigger a spurious `ServerStartReload`.
    pub fn equip_player_weapon_with_ammo(
        &mut self,
        connection_id: u32,
        item: &ark_gameplay::inventory::PrimalItem,
        reserve_ammo: i32,
        world_time: f64,
    ) -> Option<NetworkGuid> {
        let g = self.player_guids.get(&connection_id).copied()?;
        let (pkg_path, weap_cls) = self.resolve_weapon_template(&item.class_name)?;
        let pkg_path = self.rewrite_numeric_mod_path(&pkg_path);
        let weap_arch = self
            .udp
            .net
            .guid_cache
            .register_class_and_archetype(&pkg_path, &weap_cls, Guid::ZERO)
            .2;
        let (char_loc, char_rot) = self
            .udp
            .net
            .actors
            .get(&g.character)
            .map(|a| (a.meta.location, a.rotation))
            .unwrap_or((NetVec3::ZERO, NetRotator::ZERO));
        let weapon_guid = self
            .udp
            .net
            .spawn_actor(
                weapon_network_class(&pkg_path, &weap_cls),
                weap_arch,
                format!("{weap_cls}_{connection_id}_{}", item.id),
                char_loc,
                char_rot,
            )
            .ok()?;
        if let Some(a) = self.udp.net.actors.get_mut(&weapon_guid) {
            a.meta.owner_connection = Some(connection_id);
            a.meta.always_relevant = true;
            a.meta.net_priority = 7.2;
        }
        self.udp
            .net
            .set_actor_property(weapon_guid, "bHidden", PropValue::Bool(false));
        self.udp.net.set_actor_property(weapon_guid, "Role", PropValue::Byte(3));
        // Owner sees AutonomousProxy (2); `replayout` downgrades it to SimulatedProxy (1) for others.
        self.udp
            .net
            .set_actor_property(weapon_guid, "RemoteRole", PropValue::Byte(2));
        self.udp
            .net
            .set_actor_property(weapon_guid, "Owner", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "Instigator", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "MyPawn", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "bIsAccessoryActive", PropValue::Bool(false));
        self.udp
            .net
            .set_actor_property(weapon_guid, "bNetLoopedSimulatingWeaponFire", PropValue::Bool(false));
        self.udp
            .net
            .set_actor_property(weapon_guid, "CurrentAmmo", PropValue::Int32(reserve_ammo.max(0)));
        self.udp
            .net
            .set_actor_property(weapon_guid, "CurrentAmmoInClip", PropValue::Int32(item.weapon_clip_ammo.min(i32::MAX as u32) as i32));
        if let Some(info) = self.build_item_net_info(item, None, world_time) {
            self.udp.net.set_actor_property(
                weapon_guid,
                "AssociatedItemNetInfo",
                PropValue::ItemNetInfo(Box::new(info)),
            );
        }
        self.publish_weapon(connection_id, g.character, weapon_guid, world_time);
        Some(weapon_guid)
    }
}
