use super::*;

impl DedicatedNetServer {
    /// Sends a Server -> Client RPC on `actor_guid` to `connection_id`.
    ///
    /// `ClientRefreshDinoOrderGroup` expands into stock's 10-group refresh
    /// (`groupIndex = 0..=9`, `UseCurrentlySelectedGroup = 0`) with clean empty group
    /// data (`["", [], []]`) whenever no real dino group data is supplied, never the old
    /// fabricated `"Group N"` / `"Dino N"` labels. Stock only has 10 order groups (0..=9);
    /// sending groupIndex >= 10 writes out-of-bounds on the client and crashes `FMallocBinned`.
    pub fn send_client_rpc(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        if func_name == "ClientRefreshDinoOrderGroup" {
            let empty_group = PropValue::Struct(vec![
                PropValue::Str(String::new()),
                PropValue::Array(Vec::new()),
                PropValue::Array(Vec::new()),
            ]);
            // Preserve a supplied group only when it is real data; reject the old
            // fabricated `"Group N"` / `"Dino N"` labels and emit every empty slot cleanly.
            let supplied = match (args.first(), args.get(1)) {
                (Some(PropValue::Int32(idx)), Some(data @ PropValue::Struct(fields)))
                    if (0..10).contains(idx) =>
                {
                    let mut fake = matches!(
                        fields.first(),
                        Some(PropValue::Str(name)) if name.starts_with("Group ")
                    );
                    if let Some(PropValue::Array(ids)) = fields.get(2) {
                        for entry in ids {
                            if let PropValue::Struct(entry_fields) = entry
                                && matches!(
                                    entry_fields.get(2),
                                    Some(PropValue::Str(name)) if name.starts_with("Dino ")
                                )
                            {
                                fake = true;
                            }
                        }
                    }
                    (!fake).then(|| (*idx, data.clone()))
                }
                _ => None,
            };
            for group_index in 0..10 {
                let group_data = match &supplied {
                    Some((idx, data)) if *idx == group_index => data.clone(),
                    _ => empty_group.clone(),
                };
                self.send_client_rpc_raw(
                    connection_id,
                    actor_guid,
                    func_name,
                    &[PropValue::Int32(group_index), group_data, PropValue::Int32(0)],
                )?;
            }
            return Ok(());
        }
        self.send_client_rpc_raw(connection_id, actor_guid, func_name, args)
    }

    fn send_client_rpc_raw(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        let actor = self
            .actors
            .get(&actor_guid)
            .ok_or_else(|| format!("actor {actor_guid:?} not found"))?;
        let layout = self
            .layouts
            .get(&actor.class_name)
            .ok_or_else(|| format!("missing RepLayout {}", actor.class_name))?;
        let net_cache = self
            .net_caches
            .get(actor.rpc_table.unwrap_or(&actor.class_name))
            .ok_or_else(|| format!("missing ClassNetCache {}", actor.class_name))?;

        let actor_class = actor.class_name.as_str();
        let client = self
            .clients
            .get_mut(&connection_id)
            .ok_or_else(|| format!("client {connection_id} not found"))?;
        if !client.has_initialized_level_for(&actor.meta) {
            return Ok(());
        }
        if skip_unreliable_rpc(&client.conn, net_cache, func_name) {
            return Ok(());
        }
        let peer = client.addr;
        if !client.actor_channels.contains_key(&actor_guid) {
            client.alloc_actor_channel(actor_guid, layout);
        }
        let ch = client.actor_channels.get(&actor_guid).unwrap();
        let (bunch, exports) =
            ch.build_rpc_bunch(net_cache, actor_guid, func_name, args, &mut client.package_map, &self.guid_cache)?;
        let num_bits = bunch.num_bits;
        let reliable = bunch.reliable;
        let ch_index = bunch.ch_index;
        let bunch_hex: String = bunch.data.iter().take(54).map(|b| format!("{b:02x}")).collect();
        client.conn.send_bunch(bunch)?;
        client.pending_packet_exports.extend(exports.iter().copied());
        if self.trace.is_some() {
            let rpc_label = format!("{actor_class}::{func_name}");
            self.emit_trace(
                &NetTraceRecord::new(self.sim_time, TraceDir::Out, "rpc")
                    .with_peer(peer)
                    .with_conn(connection_id)
                    .with_channel(ch_index, "Actor", None)
                    .with_flags(reliable, false, false, false)
                    .with_name(rpc_label)
                    .with_bits(num_bits)
                    .with_detail(format!(
                        "actor={} args={} exports={} hex={}",
                        actor_guid.0,
                        args.len(),
                        exports.len(),
                        bunch_hex
                    )),
            );
        }
        Ok(())
    }

    /// Sends a Server -> Client RPC targeting an attached subobject (such as
    /// `UCharacterMovementComponent::ClientAckGoodMove` / `ClientAdjustPosition`).
    pub fn send_subobject_client_rpc(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        subobject_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        let actor = self
            .actors
            .get(&actor_guid)
            .ok_or_else(|| format!("actor {actor_guid:?} not found"))?;
        let sub = actor
            .subobjects
            .iter()
            .find(|s| s.guid == subobject_guid)
            .ok_or_else(|| format!("subobject {subobject_guid:?} not found on {actor_guid:?}"))?;
        let sub_class_guid = sub.class_guid;
        let stably_named = sub.stably_named;
        let actor_layout = self
            .layouts
            .get(&actor.class_name)
            .ok_or_else(|| format!("missing RepLayout {}", actor.class_name))?;
        let sub_net_cache = self
            .net_caches
            .get(&sub.class_name)
            .ok_or_else(|| format!("missing ClassNetCache {}", sub.class_name))?;

        let sub_class_name = sub.class_name.as_str();
        let client = self
            .clients
            .get_mut(&connection_id)
            .ok_or_else(|| format!("client {connection_id} not found"))?;
        if !client.has_initialized_level_for(&actor.meta) {
            return Ok(());
        }
        if skip_unreliable_rpc(&client.conn, sub_net_cache, func_name) {
            if self.trace.is_some() {
                let balance = client.conn.queued_bits;
                self.emit_trace(&NetTraceRecord::new(self.sim_time, TraceDir::Out, "unreliable_skipped")
                    .with_conn(connection_id)
                    .with_name(func_name)
                    .with_detail(format!("queued_bits={balance}")));
            }
            return Ok(());
        }
        let peer = client.addr;
        if !client.actor_channels.contains_key(&actor_guid) {
            client.alloc_actor_channel(actor_guid, actor_layout);
        }
        let ch = client.actor_channels.get(&actor_guid).unwrap();
        let (bunch, exports) = ch.build_subobject_rpc_bunch(
            sub_net_cache,
            subobject_guid,
            sub_class_guid,
            stably_named,
            func_name,
            args,
            &mut client.package_map,
            &self.guid_cache,
        )?;
        let num_bits = bunch.num_bits;
        let reliable = bunch.reliable;
        let ch_index = bunch.ch_index;
        client.conn.send_bunch(bunch)?;
        client.pending_packet_exports.extend(exports.iter().copied());
        if self.trace.is_some() {
            let rpc_label = format!("{sub_class_name}::{func_name}");
            self.emit_trace(
                &NetTraceRecord::new(self.sim_time, TraceDir::Out, "rpc")
                    .with_peer(peer)
                    .with_conn(connection_id)
                    .with_channel(ch_index, "Actor", None)
                    .with_flags(reliable, false, false, false)
                    .with_name(rpc_label)
                    .with_bits(num_bits)
                    .with_detail(format!(
                        "actor={} sub={} args={} exports={}",
                        actor_guid.0,
                        subobject_guid.0,
                        args.len(),
                        exports.len()
                    )),
            );
        }
        Ok(())
    }

    /// Sends a stock `AShooterPlayerController::ClientChatMessage` (`FieldNetIndex = 128`,
    /// 13-field `FChatMessage` struct) to `connection_id` so the message renders on the client HUD.
    #[allow(clippy::too_many_arguments)]
    pub fn send_client_chat_message(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        sender_name: &str,
        sender_steam_name: &str,
        sender_tribe_name: &str,
        sender_id: u32,
        message: &str,
        sender_team_index: i32,
        received_time: f64,
        send_mode: u8,
        user_id: &str,
    ) -> Result<(), String> {
        let chat_struct = PropValue::Struct(vec![
            PropValue::Str(sender_name.to_string()),
            PropValue::Str(sender_steam_name.to_string()),
            PropValue::Str(sender_tribe_name.to_string()),
            PropValue::UInt32(sender_id),
            PropValue::Str(message.to_string()),
            PropValue::Str(String::new()), // Receiver
            PropValue::Int32(sender_team_index),
            PropValue::Double(received_time),
            PropValue::Byte(send_mode),
            PropValue::UInt32(0), // RadioFrequency
            PropValue::Byte(0),   // ChatType (0 = GlobalChatList)
            PropValue::Object(NetworkGuid::INVALID), // SenderIcon
            PropValue::Str(user_id.to_string()),
        ]);
        self.send_client_rpc(connection_id, pc_guid, "ClientChatMessage", &[chat_struct])
    }

    /// Number of unacknowledged reliable bunches currently in flight on `actor_guid`'s
    /// channel for `connection_id` (`0` if the client or channel is not open).
    pub fn reliable_in_flight_for_actor(&self, connection_id: u32, actor_guid: NetworkGuid) -> usize {
        let Some(client) = self.clients.get(&connection_id) else {
            return 0;
        };
        let Some(ach) = client.actor_channels.get(&actor_guid) else {
            return 0;
        };
        client.conn.channel_reliable_in_flight(ach.ch_index)
    }

    /// Sends `AShooterPlayerController::ClientAddActorItem` (`FieldNetIndex = 122`) to add a live
    /// replicated `FItemNetInfo` to `inv_guid` on the client HUD/inventory/hotbar.
    pub fn send_client_add_actor_item(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item: ItemNetInfo,
        equip_item: bool,
        show_hud_notification: bool,
    ) -> Result<(), String> {
        if self.trace.is_some() {
            eprintln!("net: item cid={connection_id} id={}:{} guid={} path={:?} stats={} engram={}",
                item.item_id1, item.item_id2, item.item_archetype.0,
                self.guid_cache.full_path(item.item_archetype), item.use_item_stats, item.is_engram);
        }
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientAddActorItem",
            &[
                PropValue::Object(inv_guid),
                PropValue::ItemNetInfo(Box::new(item)),
                PropValue::Bool(equip_item),
                PropValue::Bool(show_hud_notification),
            ],
        )
    }

    /// Sends `AShooterPlayerController::ClientUpdateItemQuantity` (`FieldNetIndex = 228`).
    pub fn send_client_update_item_quantity(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        quantity: i32,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientUpdateItemQuantity",
            &[PropValue::Object(inv_guid), item_id, PropValue::Int32(quantity)],
        )
    }

    /// Sends `AShooterPlayerController::ClientRemoveActorItem` (`FieldNetIndex = 190`).
    pub fn send_client_remove_actor_item(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        show_hud_message: bool,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientRemoveActorItem",
            &[
                PropValue::Object(inv_guid),
                item_id,
                PropValue::Bool(show_hud_message),
            ],
        )
    }

    /// Sends `AShooterPlayerController::ClientNotifyUnlockedEngram` (`FieldNetIndex = 169`).
    pub fn send_client_notify_unlocked_engram(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        item_class_guid: NetworkGuid,
        is_tek_gram: bool,
    ) -> Result<(), String> {
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientNotifyUnlockedEngram",
            &[PropValue::Object(item_class_guid), PropValue::Bool(is_tek_gram)],
        )
    }

    /// Sends stock `AShooterPlayerController::ClientRunLocalConsoleCommand` (`FieldNetIndex = 195`,
    /// `Command: StrProperty, bWriteToLog: BoolProperty`) so the client executes a local console
    /// command (used for the seamless-handover `arkmods reconnect <line>` instruction).
    pub fn send_client_run_local_console_command(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        command: &str,
        write_to_log: bool,
    ) -> Result<(), String> {
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientRunLocalConsoleCommand",
            &[PropValue::Str(command.to_string()), PropValue::Bool(write_to_log)],
        )
    }

    /// Sends stock `APlayerController::ClientTravelInternal` (`FieldNetIndex = 82`,
    /// `URL: StrProperty, TravelType: ByteProperty(4:ETravelType), bSeamless: BoolProperty,
    /// MapPackageGuid: FGuid/4xInt`) so a vanilla client travels to `url` (used for the
    /// seamless-handover reconnect of clients without the OpenARK payload).
    pub fn send_client_travel(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        url: &str,
        travel_type: u8,
        seamless: bool,
        package_guid: [i32; 4],
    ) -> Result<(), String> {
        let guid = PropValue::Struct(
            package_guid
                .iter()
                .map(|&v| PropValue::Int32(v))
                .collect::<Vec<_>>(),
        );
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientTravelInternal",
            &[
                PropValue::Str(url.to_string()),
                PropValue::Byte(travel_type),
                PropValue::Bool(seamless),
                guid,
            ],
        )
    }

    /// Sends `UPrimalInventoryComponent::NetAddItemToSlot` (`FieldNetIndex = 6`) on the
    /// character's inventory subobject so the item appears in the client's HUD hotbar slot `0..9`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_net_add_item_to_slot(
        &mut self,
        connection_id: u32,
        character_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        slot_index: i32,
        force: bool,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_subobject_client_rpc(
            connection_id,
            character_guid,
            inv_guid,
            "NetAddItemToSlot",
            &[item_id, PropValue::Int32(slot_index), PropValue::Bool(force)],
        )
    }
}
