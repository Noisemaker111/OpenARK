//! Gameplay owns the original containers (including offline names and opaque
//! fields). The live registry and social dispatcher hold changes since boot.
//! Build the merged file afresh each time so a retry never doubles the log.
use super::{Batch, GameplayWorld, LiveDispatchers};
use crate::rpc_tribe_social::TRIBE_LOG_MAX_ENTRIES;
use ark_mods_runtime::profiles::{ArkTribe, StrProperty, StrProps};
use std::{collections::BTreeSet, path::Path};

pub(super) fn stage(batch: &mut Batch, gameplay: &GameplayWorld, live: Option<&LiveDispatchers>) -> Result<(), String> {
    let mut ids: BTreeSet<_> = gameplay.tribe_files.keys().copied().collect();
    if let Some(live) = live {
        ids.extend(live.tribes.tribes.keys().copied());
    }
    for tid in ids.into_iter().filter(|&t| t > 0) {
        let original = gameplay.tribe_files.get(&tid);
        let bytes = match live.filter(|l| l.tribes.tribes.contains_key(&tid)) {
            Some(live) => merged(gameplay, live, tid, original)
                .map_err(|e| format!("{tid}.arktribe: {e}"))?
                .write(),
            None => original.unwrap().write(),
        };
        batch.stage(Path::new(&format!("{tid}.arktribe")), &bytes)?;
    }
    Ok(())
}

fn merged(
    gameplay: &GameplayWorld,
    live: &LiveDispatchers,
    tid: i32,
    original: Option<&ArkTribe>,
) -> Result<ArkTribe, String> {
    let tribe = &live.tribes.tribes[&tid];
    let owner = u32::try_from(tribe.owner_id).map_err(|_| "invalid owner id")?;
    let member_name = |id: u32| {
        gameplay
            .profiles
            .values()
            .find(|p| p.player_data_id() == Some(u64::from(id)))
            .and_then(|p| p.character_name())
            .or_else(|| {
                live.combat
                    .players
                    .get(&u64::from(id))
                    .map(|p| p.combatant.name.clone())
            })
            .unwrap_or_else(|| format!("Player{id}"))
    };
    let mut file = original
        .cloned()
        .unwrap_or_else(|| ArkTribe::new_minimal(tid, &tribe.name, owner, &member_name(owner), "TheIsland"));
    let baseline = gameplay.tribes.tribes.get(&tid);
    let mut members = file.members_player_data_ids();
    let mut names = file.members_player_names();
    let mut admins: BTreeSet<_> = file.tribe_admins().into_iter().collect();
    let mut added = Vec::new();
    for (&id, member) in &tribe.members {
        // A native survivor uses the full Steam ID in the profile. The
        // tribe stores its low 32 bits. Hydrating both adds a second
        // registry key for the same member, not another name/admin slot.
        if id > u64::from(u32::MAX) && members.contains(&(id as u32)) {
            continue;
        }
        let pid = u32::try_from(id).map_err(|_| "invalid member id")?;
        if !members.contains(&pid) {
            added.push(pid);
        }
        // Hydration only marks the owner admin. Don't drop saved admins
        // merely because the live registry lacks their original flag.
        if baseline
            .and_then(|b| b.members.get(&id))
            .is_none_or(|b| b.is_admin != member.is_admin)
        {
            if member.is_admin {
                admins.insert(pid);
            } else {
                admins.remove(&pid);
            }
        }
    }
    added.sort_unstable();
    for id in added {
        names.push(member_name(id));
        members.push(id);
    }
    let old_members = file.members_player_data_ids();
    let old_admins = file.tribe_admins();
    let old_name = file.tribe_name();
    let old_owner = file.owner_player_data_id();
    let root = file.container.root_mut().ok_or("empty tribe container")?;
    root.properties.mutate_struct("TribeData", |data| {
        if old_name.as_deref() != Some(&tribe.name) {
            data.upsert(StrProperty::new_str("TribeName", &tribe.name));
        }
        if old_owner != Some(owner) {
            data.upsert(StrProperty::new_u32("OwnerPlayerDataID", owner));
        }
        if members != old_members {
            data.upsert(StrProperty::new_u32_array("MembersPlayerDataID", &members));
            data.upsert(StrProperty::new_string_array("MembersPlayerName", &names));
        }
        if admins != old_admins.into_iter().collect() {
            data.upsert(StrProperty::new_u32_array(
                "TribeAdmins",
                &admins.into_iter().collect::<Vec<_>>(),
            ));
        }
        if let Some(g) = live.tribe_social.governments.get(&tid) {
            let mut gov = data
                .find("TribeGovernment")
                .map(|p| p.as_struct_props())
                .transpose()?
                .unwrap_or_else(|| StrProps {
                    props: vec![],
                    end: ue_archive::ArkStr::new("None"),
                });
            for (key, value) in [
                ("TribeGovern_PinCodeMode", g.pin_code_mode),
                ("TribeGovern_DinoOwnership", g.dino_ownership_mode),
                ("TribeGovern_StructureOwnership", g.structure_ownership_mode),
                ("TribeGovern_DinoTamingMode", g.dino_taming_mode),
                ("TribeGovern_DinoUnclaimAdminOnly", g.dino_unclaim_admin_only),
            ] {
                gov.upsert(StrProperty::new_i32(key, value));
            }
            data.upsert(StrProperty::new_bool("bSetGovernment", true));
            data.upsert(StrProperty::new_struct("TribeGovernment", "TribeGovernment", &gov));
        }
        if let Some(entries) = live.tribe_social.logs.get(&tid) {
            let mut logs = data
                .find("TribeLog")
                .map(|p| p.as_string_array())
                .transpose()?
                .unwrap_or_default();
            let index = data.find("LogIndex").and_then(StrProperty::as_i32).unwrap_or(0);
            logs.extend(entries.iter().cloned());
            logs.drain(..logs.len().saturating_sub(TRIBE_LOG_MAX_ENTRIES));
            data.upsert(StrProperty::new_string_array("TribeLog", &logs));
            data.upsert(StrProperty::new_i32(
                "LogIndex",
                index.saturating_add(entries.len() as i32),
            ));
        }
        Ok(())
    })?;
    Ok(file)
}
