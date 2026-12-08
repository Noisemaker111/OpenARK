//! Policy-gated live player loadout, hotbar, shoulder pet, and ridden mount inspection with compact JSON chunking.
use crate::map_social::{Identity, MAX_WIRE_LEN, PlayersVisible, can_inspect};
use ark_contracts::kv::json_quote;

pub const INSPECT_COOLDOWN_MS: u64 = 250;
pub const MAX_HOTBAR_SLOTS: usize = 10;
pub const EQUIP_TYPE_DINO_SADDLE: u8 = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct ItemInspect {
    pub eq: Option<u8>,
    pub slot: Option<u8>,
    pub cls: String,
    pub name: String,
    pub quality: u8,
    pub rating: f32,
    pub dur: f32,
    pub max_dur: f32,
    pub qty: i32,
    pub is_bp: bool,
    pub is_tek: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DinoInspect {
    pub cls: String,
    pub name: String,
    pub species: String,
    pub lvl: i32,
    pub hp: f32,
    pub max_hp: f32,
    pub saddle: Option<ItemInspect>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadoutInspect {
    pub steam64: u64,
    pub pid: i64,
    pub name: String,
    pub tribe: String,
    pub tribe_id: i32,
    pub alive: bool,
    pub lvl: i32,
    pub hp: f32,
    pub max_hp: f32,
    pub eq: Vec<ItemInspect>,
    pub hb: Vec<ItemInspect>,
    pub pet: Option<DinoInspect>,
    pub mount: Option<DinoInspect>,
}

pub fn is_inspect_command(text: &str) -> bool {
    text.trim_start().starts_with("arkmods inspect ")
}

/// Parses `arkmods inspect <target_steam64_or_id>`.
pub fn parse_inspect_command(text: &str) -> Option<u64> {
    let arg = text.trim().strip_prefix("arkmods inspect ")?.trim();
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    arg.parse::<u64>().ok().filter(|&v| v > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectError {
    NotFound,
    Forbidden,
    RateLimited,
}

impl InspectError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::RateLimited => "rate_limited",
        }
    }

    pub fn to_wire(self) -> String {
        format!("inspect_res {{\"ok\":false,\"err\":\"{}\"}}", self.as_str())
    }
}

/// Pure policy & cooldown gate for `arkmods inspect`.
pub fn authorize_inspect(
    policy: PlayersVisible,
    viewer: Identity,
    target: Option<Identity>,
    now_ms: u64,
    last_req_ms: Option<u64>,
) -> Result<(), InspectError> {
    if let Some(prev) = last_req_ms
        && now_ms.saturating_sub(prev) < INSPECT_COOLDOWN_MS
    {
        return Err(InspectError::RateLimited);
    }
    let Some(t) = target else {
        return Err(InspectError::NotFound);
    };
    if !can_inspect(policy, viewer, t) {
        return Err(InspectError::Forbidden);
    }
    Ok(())
}

fn clean_str(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn fmt_f32(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 1e-4 {
        format!("{:.0}", rounded)
    } else {
        format!("{:.1}", rounded)
    }
}

fn write_item_json(out: &mut String, it: &ItemInspect) {
    out.push('{');
    if let Some(eq) = it.eq {
        out.push_str(&format!("\"eq\":{eq},"));
    }
    if let Some(slot) = it.slot {
        out.push_str(&format!("\"slot\":{slot},"));
    }
    out.push_str(&format!(
        "\"cls\":{},\"n\":{},\"q\":{},\"r\":{},\"d\":{}",
        json_quote(&clean_str(&it.cls, 64)),
        json_quote(&clean_str(&it.name, 40)),
        it.quality,
        fmt_f32(it.rating),
        fmt_f32(it.dur),
    ));
    if it.max_dur.is_finite() && it.max_dur > 0.0 {
        out.push_str(&format!(",\"md\":{}", fmt_f32(it.max_dur)));
    }
    if it.qty > 1 {
        out.push_str(&format!(",\"qty\":{}", it.qty));
    }
    if it.is_bp {
        out.push_str(",\"bp\":true");
    }
    if it.is_tek {
        out.push_str(",\"tek\":true");
    }
    if it.active {
        out.push_str(",\"act\":true");
    }
    out.push('}');
}

fn write_dino_json(out: &mut String, d: &DinoInspect) {
    out.push_str(&format!(
        "{{\"cls\":{},\"n\":{},\"sp\":{},\"lvl\":{},\"hp\":[{},{}]",
        json_quote(&clean_str(&d.cls, 64)),
        json_quote(&clean_str(&d.name, 40)),
        json_quote(&clean_str(&d.species, 40)),
        d.lvl.max(0),
        fmt_f32(d.hp.max(0.0)),
        fmt_f32(d.max_hp.max(0.0)),
    ));
    if let Some(ref s) = d.saddle {
        out.push_str(",\"saddle\":");
        write_item_json(out, s);
    }
    out.push('}');
}

/// Serializes a full loadout inspection snapshot into compact, properly escaped JSON.
pub fn encode_inspect_json(data: &LoadoutInspect) -> String {
    let mut out = String::with_capacity(512);
    out.push_str(&format!(
        "{{\"ok\":true,\"s64\":\"{}\",\"pid\":{},\"n\":{},\"tr\":{},\"tid\":{},\"alive\":{},\"lvl\":{},\"hp\":[{},{}],\"eq\":[",
        data.steam64,
        data.pid,
        json_quote(&clean_str(&data.name, 40)),
        json_quote(&clean_str(&data.tribe, 40)),
        data.tribe_id,
        data.alive,
        data.lvl.max(0),
        fmt_f32(data.hp.max(0.0)),
        fmt_f32(data.max_hp.max(0.0)),
    ));
    for (i, it) in data.eq.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_item_json(&mut out, it);
    }
    out.push_str("],\"hb\":[");
    for (i, it) in data.hb.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_item_json(&mut out, it);
    }
    out.push_str("],\"pet\":");
    match &data.pet {
        Some(pet) => write_dino_json(&mut out, pet),
        None => out.push_str("null"),
    }
    out.push_str(",\"mount\":");
    match &data.mount {
        Some(mount) => write_dino_json(&mut out, mount),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// Wraps an inspect JSON string into either a single `inspect_res <json>` message (when it fits
/// inside `max_len`) or UTF-8-safe `inspect_part <seq>/<total> <chunk>` packets for UE4 bunch safety.
pub fn encode_inspect_messages(json: &str, max_len: usize) -> Vec<String> {
    const SINGLE_PREFIX: &str = "inspect_res ";
    if SINGLE_PREFIX.len() + json.len() <= max_len {
        return vec![format!("{SINGLE_PREFIX}{json}")];
    }
    let chunk_budget = max_len.saturating_sub(24).max(64);
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0usize;
    while start < json.len() {
        let mut end = (start + chunk_budget).min(json.len());
        while end > start && !json.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // Single character exceeds budget (unreachable with budget >= 64, kept for safety).
            end = json[start..].chars().next().map_or(json.len(), |c| start + c.len_utf8());
        }
        parts.push(&json[start..end]);
        start = end;
    }
    let total = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| format!("inspect_part {}/{total} {p}", i + 1))
        .collect()
}

#[cfg(target_os = "linux")]
pub use live::client_command;

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::map_social;
    use crate::players::{self, Player};
    use ark_contracts::kv::now_unix_ms;
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, read_tarray, weak_get};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;

    thread_local! {
        static LAST_REQ: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
    }

    fn identity_of(p: Player) -> Identity {
        Identity {
            steam64: players::steam_id(p),
            player_id: players::player_data_id(p),
            tribe_id: players::tribe_id(p),
        }
    }

    fn read_level_and_hp(character: usize) -> (i32, f32, f32) {
        if !unsafe { is_valid_uobj(character) } {
            return (0, 0.0, 0.0);
        }
        let sc = reflect::get::<usize>(character, "MyCharacterStatusComponent").unwrap_or(0);
        let lvl = if unsafe { is_valid_uobj(sc) } {
            reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(0)
                + i32::from(reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0))
        } else {
            0
        };
        let mut hp = reflect::get::<f32>(character, "ReplicatedCurrentHealth").unwrap_or(0.0);
        let mut max_hp = reflect::get::<f32>(character, "ReplicatedMaxHealth").unwrap_or(0.0);
        if max_hp <= 0.01 && unsafe { is_valid_uobj(sc) } {
            hp = reflect::offset(sc, "CurrentStatusValues")
                .map(|o| unsafe { *((sc + o) as *const f32) })
                .unwrap_or(hp);
            max_hp = reflect::offset(sc, "MaxStatusValues")
                .map(|o| unsafe { *((sc + o) as *const f32) })
                .unwrap_or(max_hp);
        }
        (lvl, hp, max_hp)
    }

    fn read_item(item: usize, eq: Option<u8>, slot: Option<u8>, active_item: usize) -> Option<ItemInspect> {
        if !unsafe { is_valid_uobj(item) } {
            return None;
        }
        let cls = reflect::class_name(item);
        let custom = reflect::get_fstring(item, "CustomItemName").unwrap_or_default();
        let desc = reflect::get_fstring(item, "DescriptiveNameBase").unwrap_or_default();
        let name = if !custom.trim().is_empty() {
            custom
        } else if !desc.trim().is_empty() {
            desc
        } else {
            cls.clone()
        };
        let quality = reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0);
        let rating = reflect::get::<f32>(item, "ItemRating").unwrap_or(0.0);
        let dur = reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0);
        let max_dur = reflect::get::<f32>(item, "SavedDurability")
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let qty = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(1).max(1);
        let is_bp = reflect::get_bool(item, "bIsBlueprint").unwrap_or(false);
        let is_tek = reflect::get_bool(item, "bTekItem").unwrap_or(false);
        Some(ItemInspect {
            eq,
            slot,
            cls,
            name,
            quality,
            rating,
            dur,
            max_dur,
            qty,
            is_bp,
            is_tek,
            active: active_item != 0 && item == active_item,
        })
    }

    fn read_dino(dino: usize) -> Option<DinoInspect> {
        if !unsafe { is_valid_uobj(dino) } || !reflect::is_a(dino, "PrimalDinoCharacter") {
            return None;
        }
        let cls = reflect::class_name(dino);
        let species = reflect::get_fstring(dino, "DescriptiveName")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cls.clone());
        let name = reflect::get_fstring(dino, "TamedName")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| species.clone());
        let (lvl, hp, max_hp) = read_level_and_hp(dino);
        let mut saddle = None;
        if let Some(inv) = reflect::get::<usize>(dino, "MyInventoryComponent").filter(|&i| i >= 0x10000)
            && let Some(eq_off) = reflect::offset(inv, "EquippedItems")
        {
            let (data_raw, num) = unsafe { read_tarray(inv + eq_off) };
            if !data_raw.is_null() {
                let items = data_raw as *const usize;
                for i in 0..num.min(32) {
                    let it = unsafe { *items.add(i) };
                    if unsafe { is_valid_uobj(it) }
                        && reflect::get::<u8>(it, "MyEquipmentType") == Some(EQUIP_TYPE_DINO_SADDLE)
                    {
                        saddle = read_item(it, Some(EQUIP_TYPE_DINO_SADDLE), None, 0);
                        break;
                    }
                }
            }
        }
        Some(DinoInspect { cls, name, species, lvl, hp, max_hp, saddle })
    }

    fn build_loadout(target: Player) -> LoadoutInspect {
        let id = identity_of(target);
        let name = players::name(target);
        let tribe = players::tribe_name(target);
        let (survivor, ridden_dino) = players::resolve_survivor(target.pc);
        let alive = survivor != 0 && !reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
        let (lvl, hp, max_hp) = if survivor != 0 { read_level_and_hp(survivor) } else { (0, 0.0, 0.0) };

        let active_item = if alive {
            reflect::get::<usize>(survivor, "CurrentWeapon")
                .filter(|&w| w >= 0x10000)
                .and_then(|w| reflect::get::<usize>(w, "AssociatedPrimalItem"))
                .unwrap_or(0)
        } else {
            0
        };

        let mut eq = Vec::new();
        let mut hb = Vec::new();
        if survivor != 0
            && let Some(inv) = reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| i >= 0x10000)
        {
            if let Some(eq_off) = reflect::offset(inv, "EquippedItems") {
                let (data_raw, num) = unsafe { read_tarray(inv + eq_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for i in 0..num.min(32) {
                        let it = unsafe { *items.add(i) };
                        if unsafe { is_valid_uobj(it) } {
                            let eq_type = reflect::get::<u8>(it, "MyEquipmentType").unwrap_or(255);
                            if let Some(entry) = read_item(it, Some(eq_type), None, active_item) {
                                eq.push(entry);
                            }
                        }
                    }
                }
            }
            if let Some(slots_off) = reflect::offset(inv, "ItemSlots") {
                let (data_raw, num) = unsafe { read_tarray(inv + slots_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for slot in 0..num.min(MAX_HOTBAR_SLOTS) {
                        let it = unsafe { *items.add(slot) };
                        if let Some(entry) = read_item(it, None, Some(slot as u8), active_item) {
                            hb.push(entry);
                        }
                    }
                }
            }
            // Fallback: if ItemSlots was empty, scan InventoryItems for slotted items (SlotIndex 0..10).
            if hb.is_empty()
                && let Some(inv_off) = reflect::offset(inv, "InventoryItems")
            {
                let (data_raw, num) = unsafe { read_tarray(inv + inv_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for i in 0..num.min(512) {
                        let it = unsafe { *items.add(i) };
                        if unsafe { is_valid_uobj(it) }
                            && let Some(s) = reflect::get::<i32>(it, "SlotIndex")
                            && (0..MAX_HOTBAR_SLOTS as i32).contains(&s)
                            && let Some(entry) = read_item(it, None, Some(s as u8), active_item)
                        {
                            hb.push(entry);
                        }
                    }
                    hb.sort_by_key(|it| it.slot.unwrap_or(255));
                }
            }
        }

        let pet_ptr = if survivor != 0 {
            reflect::get::<WeakPtr>(survivor, "MountedDino").map_or(0, |w| weak_get(&w))
        } else {
            0
        };
        let mount_ptr = if ridden_dino != 0 {
            ridden_dino
        } else if survivor != 0 {
            reflect::get::<WeakPtr>(survivor, "RidingDino").map_or(0, |w| weak_get(&w))
        } else {
            0
        };

        LoadoutInspect {
            steam64: id.steam64,
            pid: id.player_id,
            name,
            tribe,
            tribe_id: id.tribe_id,
            alive,
            lvl,
            hp,
            max_hp,
            eq,
            hb,
            pet: read_dino(pet_ptr),
            mount: read_dino(mount_ptr),
        }
    }

    /// Handles `arkmods inspect <target_steam64_or_id>`, enforcing `map_players_visible` policy.
    pub fn client_command(dir: &Path, _gm: usize, p: Player, on: &[Player], text: &str) {
        let Some(query) = parse_inspect_command(text) else {
            players::send(p, &InspectError::NotFound.to_wire());
            return;
        };
        let now = now_unix_ms();
        let last = LAST_REQ.with(|m| m.borrow().get(&p.pc).copied());
        let viewer = identity_of(p);
        let target_player = on.iter().copied().find(|&cand| identity_of(cand).matches_query(query));
        let target_id = target_player.map(identity_of);
        let policy = map_social::current_policy(dir);

        if let Err(err) = authorize_inspect(policy.players_visible, viewer, target_id, now, last) {
            players::send(p, &err.to_wire());
            return;
        }
        LAST_REQ.with(|m| {
            let mut map = m.borrow_mut();
            map.retain(|pc, _| on.iter().any(|pl| pl.pc == *pc));
            map.insert(p.pc, now);
        });
        let loadout = build_loadout(target_player.unwrap());
        let json = encode_inspect_json(&loadout);
        for msg in encode_inspect_messages(&json, MAX_WIRE_LEN) {
            players::send(p, &msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(steam64: u64, player_id: i64, tribe_id: i32) -> Identity {
        Identity { steam64, player_id, tribe_id }
    }

    fn sample_item(eq: Option<u8>, slot: Option<u8>, cls: &str, name: &str) -> ItemInspect {
        ItemInspect {
            eq,
            slot,
            cls: cls.into(),
            name: name.into(),
            quality: 5,
            rating: 12.75,
            dur: 420.5,
            max_dur: 500.0,
            qty: 1,
            is_bp: false,
            is_tek: true,
            active: slot == Some(0),
        }
    }

    #[test]
    fn parses_inspect_command_and_enforces_policy_and_rate_limit() {
        assert_eq!(parse_inspect_command("arkmods inspect 76561198000000042"), Some(76561198000000042));
        assert_eq!(parse_inspect_command("arkmods inspect 123456"), Some(123456));
        assert!(parse_inspect_command("arkmods inspect 0").is_none());
        assert!(parse_inspect_command("arkmods inspect abc").is_none());
        assert!(parse_inspect_command("arkmods inspect 123 extra").is_none());

        let jon = id(76561198000000001, 10, 100_001);
        let ally = id(76561198000000002, 20, 100_001);
        let stranger = id(76561198000000003, 30, 200_002);

        // Off hides others but allows self.
        assert_eq!(authorize_inspect(PlayersVisible::Off, jon, Some(ally), 1000, None), Err(InspectError::Forbidden));
        assert_eq!(authorize_inspect(PlayersVisible::Off, jon, Some(jon), 1000, None), Ok(()));

        // Tribe allows tribemates, rejects other tribes.
        assert_eq!(authorize_inspect(PlayersVisible::Tribe, jon, Some(ally), 1000, None), Ok(()));
        assert_eq!(
            authorize_inspect(PlayersVisible::Tribe, jon, Some(stranger), 1000, None),
            Err(InspectError::Forbidden)
        );

        // All allows everyone connected; missing returns NotFound.
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1000, None), Ok(()));
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, None, 1000, None), Err(InspectError::NotFound));

        // Rate limit enforced inside 250 ms window.
        assert_eq!(
            authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1100, Some(1000)),
            Err(InspectError::RateLimited)
        );
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1250, Some(1000)), Ok(()));
    }

    #[test]
    fn encodes_loadout_json_with_escaping_pet_mount_and_utf8_safe_chunking() {
        let loadout = LoadoutInspect {
            steam64: 76561198000000042,
            pid: 987654,
            name: "Jon \"Ace\" \\ Rex".into(),
            tribe: "Alpha \"Squad\"".into(),
            tribe_id: 100_001,
            alive: true,
            lvl: 105,
            hp: 420.25,
            max_hp: 500.0,
            eq: vec![
                sample_item(Some(0), None, "PrimalItemArmor_TekHelmet_C", "Tek \"Boss\" Helmet"),
                sample_item(Some(1), None, "PrimalItemArmor_TekShirt_C", "Tek Chestpiece"),
            ],
            hb: vec![
                sample_item(None, Some(0), "PrimalItem_WeaponMachinedShotgun_C", "Pump Shotgun"),
                sample_item(None, Some(1), "PrimalItemConsumable_HealSoup_C", "Medical Brew"),
            ],
            pet: Some(DinoInspect {
                cls: "Otter_Character_BP_C".into(),
                name: "Noodles 🦦".into(),
                species: "Otter".into(),
                lvl: 245,
                hp: 1200.0,
                max_hp: 1200.0,
                saddle: None,
            }),
            mount: Some(DinoInspect {
                cls: "Gigant_Character_BP_C".into(),
                name: "Chomper".into(),
                species: "Giganotosaurus".into(),
                lvl: 312,
                hp: 18500.0,
                max_hp: 20000.0,
                saddle: Some(ItemInspect {
                    eq: Some(EQUIP_TYPE_DINO_SADDLE),
                    slot: None,
                    cls: "PrimalItemArmor_GigantSaddle_C".into(),
                    name: "Ascendant Giga Saddle".into(),
                    quality: 5,
                    rating: 124.0,
                    dur: 0.0,
                    max_dur: 0.0,
                    qty: 1,
                    is_bp: false,
                    is_tek: false,
                    active: false,
                }),
            }),
        };

        let json = encode_inspect_json(&loadout);
        assert!(json.starts_with("{\"ok\":true,\"s64\":\"76561198000000042\",\"pid\":987654,"));
        assert!(json.contains("\"n\":\"Jon \\\"Ace\\\" \\\\ Rex\""));
        assert!(json.contains("\"tr\":\"Alpha \\\"Squad\\\"\""));
        assert!(json.contains("\"cls\":\"PrimalItemArmor_TekHelmet_C\""));
        assert!(json.contains("\"act\":true"));
        assert!(json.contains("\"pet\":{\"cls\":\"Otter_Character_BP_C\",\"n\":\"Noodles 🦦\""));
        assert!(json.contains("\"mount\":{\"cls\":\"Gigant_Character_BP_C\",\"n\":\"Chomper\""));
        assert!(json.contains("\"saddle\":{\"eq\":5,\"cls\":\"PrimalItemArmor_GigantSaddle_C\""));

        // Fits in one message when max_len is large enough.
        let single = encode_inspect_messages(&json, 2048);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0], format!("inspect_res {json}"));

        // Chunks cleanly at UTF-8 boundaries and reassembles verbatim!
        let chunks = encode_inspect_messages(&json, 220);
        assert!(chunks.len() >= 4);
        let mut reassembled = String::new();
        for (i, ch) in chunks.iter().enumerate() {
            assert!(ch.len() <= 220, "chunk {i} exceeded 220 bytes: {}", ch.len());
            let prefix = format!("inspect_part {}/{} ", i + 1, chunks.len());
            assert!(ch.starts_with(&prefix));
            reassembled.push_str(&ch[prefix.len()..]);
        }
        assert_eq!(reassembled, json);
    }
}
