//! Puts one lost creature back beside its owner: `ark restore creature` writes its record out of a
//! world save as `live-restore.req`, and the running map loads it here and answers.

/// First line of a request this version understands.
const FORM: &str = "restore 1";

#[derive(Debug, PartialEq)]
pub struct Request {
    pub id: String,
    pub creature: [u32; 2],
    pub team: i32,
    /// The world's clock when the save was written.
    pub saved_at: f32,
    /// Where in `record` each world-clock time stands.
    pub clocks: Vec<usize>,
    pub record: Vec<u8>,
}

/// The request's `id` line on its own, so even a request that cannot be used gets an answer.
pub fn request_id(raw: &[u8]) -> Option<String> {
    let head = std::str::from_utf8(&raw[..raw.windows(2).position(|w| w == b"\n\n")?]).ok()?;
    head.lines().find_map(|l| l.strip_prefix("id ")).map(str::to_owned)
}

/// Lines of `name value`, an empty line, then the record.
pub fn parse_request(raw: &[u8]) -> Result<Request, String> {
    let end = raw.windows(2).position(|w| w == b"\n\n").ok_or("the request has no end to its heading")?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| "the request's heading is not text")?;
    let record = raw[end + 2..].to_vec();
    let mut lines = head.lines();
    if lines.next() != Some(FORM) {
        return Err(format!("this map understands \"{FORM}\" requests only; the ark command and the map are different versions"));
    }
    let field = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')).ok_or_else(|| format!("the request has no {name}"));
    fn number<T: std::str::FromStr>(name: &str, s: &str) -> Result<T, String> {
        s.parse().map_err(|_| format!("the request's {name} is not a number: {s}"))
    }
    if field("kind")? != "creature" {
        return Err(format!("this map cannot bring back a {} yet", field("kind")?));
    }
    let ids = field("creature")?.split(' ').map(|s| number("creature", s)).collect::<Result<Vec<u32>, _>>()?;
    let creature = <[u32; 2]>::try_from(ids).map_err(|_| "the request's creature is not two numbers")?;
    let clocks = field("clocks").unwrap_or("").split(' ').filter(|s| !s.is_empty()).map(|s| number("clocks", s)).collect::<Result<Vec<usize>, _>>()?;
    let length: usize = number("length", field("length")?)?;
    if length != record.len() {
        return Err(format!("the record is {} bytes, not {length}", record.len()));
    }
    Ok(Request {
        id: field("id")?.to_owned(),
        creature,
        team: number("team", field("team")?)?,
        saved_at: f32::from_bits(number("saved_at_bits", field("saved_at_bits")?)?),
        clocks,
        record,
    })
}

/// `id <id>`, then `ok` or `error`, then what to tell the person who asked.
pub fn answer(id: &str, outcome: &Result<String, String>) -> String {
    match outcome {
        Ok(said) => format!("id {id}\nok\n{said}\n"),
        Err(why) => format!("id {id}\nerror\n{why}\n"),
    }
}

/// Points around a player to try, nearest first, the ones ahead of them before the ones behind.
/// Close enough to stay in the same room; `clear` keeps the creature's body off the player.
pub fn near_spots(at: [f32; 3], yaw_deg: f32, clear: f32) -> Vec<[f32; 2]> {
    let mut out = Vec::new();
    for ring in [0.0, 150.0, 300.0, 600.0] {
        for turn in [0.0f32, 45.0, -45.0, 90.0, -90.0, 135.0, -135.0, 180.0] {
            let r = (yaw_deg + turn).to_radians();
            out.push([at[0] + (clear + ring) * r.cos(), at[1] + (clear + ring) * r.sin()]);
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub use live::check;

#[cfg(target_os = "linux")]
mod live {
    use super::{Request, answer, near_spots, parse_request, request_id};
    use crate::map_social::{first_hit, teleport_actor_checked, tames};
    use crate::players::{self, Player};
    use ark_contracts::kv::atomic_write_logged;
    use ark_contracts::paths::{LIVE_RESTORE_REQ, LIVE_RESTORE_RES};
    use ark_server_abi::reflect_call::{ReflectValue, get_prop_by_path, set_prop_by_path};
    use ark_server_abi::saved_object::{bring_back, is_creature_alive, parse_record, shift_clocks};
    use ark_server_abi::world::{actor_location_yaw, destroy_actor, get_world_from_actor, world_time_seconds};
    use ark_server_abi::reflect;
    use std::path::Path;

    const FOOD: usize = 4;
    /// A player's own body, so a sight line does not start inside it.
    const PLAYER_RADIUS_UU: f32 = 60.0;

    /// Answers a waiting request, on the game thread between ticks.
    pub fn check(dir: &Path, gm: usize, on: &[Player]) {
        let req = dir.join(LIVE_RESTORE_REQ);
        let Ok(raw) = std::fs::read(&req) else { return };
        // Gone before anything is made: a request must never run twice.
        if let Err(e) = std::fs::remove_file(&req) {
            eprintln!("livemods: restore: cannot take the request: {e}");
            return;
        }
        let Some(id) = request_id(&raw) else {
            eprintln!("livemods: restore: a request without an id was dropped");
            return;
        };
        let outcome = parse_request(&raw).and_then(|r| run(gm, on, r));
        eprintln!("livemods: restore {id}: {outcome:?}");
        atomic_write_logged("livemods", &dir.join(LIVE_RESTORE_RES), &answer(&id, &outcome));
    }

    fn run(gm: usize, on: &[Player], mut r: Request) -> Result<String, String> {
        let world = unsafe { get_world_from_actor(gm) };
        let now = world_time_seconds(world);
        if now <= 0.0 {
            return Err("the map is not running yet".into());
        }
        if is_creature_alive(world, r.creature) {
            return Err("it is still alive on this map".into());
        }
        let (owner, at, yaw) = on
            .iter()
            .filter(|&&p| players::tribe_id(p) == r.team)
            .find_map(|&p| {
                let (survivor, mount) = p.resolve();
                let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
                if survivor == 0 || reflect::get_bool(survivor, "bIsDead") == Some(true) {
                    return None;
                }
                let (at, yaw) = actor_location_yaw(if mount != 0 { mount } else { survivor })?;
                Some((p, at, yaw))
            })
            .ok_or("nobody of its tribe is alive on the map; it goes back beside its owner, so one of them must be there")?;

        let gap = now - f64::from(r.saved_at);
        shift_clocks(&mut r.record, &r.clocks, gap)?;
        let parts = parse_record(&r.record)?;
        if (parts[0].number("DinoID1"), parts[0].number("DinoID2")) != (Some(r.creature[0]), Some(r.creature[1])) {
            return Err("the record is of another creature than the request says".into());
        }
        let (creature, changed) = unsafe { bring_back(world, &r.record, at, yaw) }?;
        if !put_beside(world, creature, at, yaw) {
            destroy_actor(world, creature);
            return Err("there is no clear ground beside the owner; stand in the open and try again".into());
        }
        let fed = feed_baby(creature);
        let name = reflect::get_fstring(creature, "TamedName").filter(|n| !n.is_empty()).unwrap_or_else(|| "The creature".into());
        let fed = match fed {
            Ok(Some((was, full))) => format!("\nIt is a baby, so it came back with full food ({full:.0}, it had {was:.0}); it eats fast, so feed it now."),
            Ok(None) => String::new(),
            Err(e) => format!("\nIts food could not be filled ({e}); feed it at once."),
        };
        let items = parts.iter().filter(|p| p.is_item).count();
        let properties: usize = parts.iter().map(|p| p.properties.len()).sum();
        let mut said = format!(
            "{name} is back beside {}: {} part(s), {items} item(s) and {properties} properties, each read back from the map and equal to the save.{fed}",
            players::name(owner),
            parts.len()
        );
        if !changed.is_empty() {
            said.push_str(&format!("\nThe game itself then changed {} of them as it woke up:", changed.len()));
            changed.iter().for_each(|c| {
                said.push_str("\n  ");
                said.push_str(c);
            });
        }
        Ok(said)
    }

    /// Onto the floor the player stands on, in their sight; else the open ground a summoned tame uses.
    fn put_beside(world: usize, creature: usize, at: [f32; 3], yaw: f32) -> bool {
        let (radius, half_height) = tames::capsule(creature);
        let clear = radius + 2.0 * PLAYER_RADIUS_UU;
        for [x, y] in near_spots(at, yaw, clear) {
            let (dx, dy) = (x - at[0], y - at[1]);
            let far = dx.hypot(dy);
            let from = [at[0] + dx / far * PLAYER_RADIUS_UU, at[1] + dy / far * PLAYER_RADIUS_UU, at[2]];
            // Past the spot by the creature's radius, so its body is not in the wall behind it.
            let to = [x + dx / far * radius, y + dy / far * radius, at[2]];
            if first_hit(world, from, to).is_some() {
                continue;
            }
            let Some(floor) = first_hit(world, [x, y, at[2]], [x, y, at[2] - 600.0]) else { continue };
            if teleport_actor_checked(creature, [x, y, floor[2] + half_height + 10.0], yaw + 180.0) {
                return true;
            }
        }
        tames::put_on_open_ground(world, creature, at, yaw).is_some()
    }

    /// `(what it had, full)` when it is a baby. The game holds the value to the baby's own limit.
    fn feed_baby(creature: usize) -> Result<Option<(f64, f64)>, String> {
        if reflect::get_bool(creature, "bIsBaby") != Some(true) {
            return Ok(None);
        }
        let read = |list: &str| match get_prop_by_path(creature, &format!("MyCharacterStatusComponent.{list}[{FOOD}]"))? {
            ReflectValue::Float(v) if v.is_finite() => Ok(v),
            other => Err(format!("{list} reads {other:?}")),
        };
        let (was, full) = (read("CurrentStatusValues")?, read("MaxStatusValues")?);
        set_prop_by_path(creature, &format!("MyCharacterStatusComponent.CurrentStatusValues[{FOOD}]"), &ReflectValue::Float(full))?;
        Ok(Some((was, full)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(head: &str, record: &[u8]) -> Vec<u8> {
        [head.as_bytes(), b"\n\n", record].concat()
    }

    const HEAD: &str = "restore 1\nid 5-6-77\nkind creature\nclass Argent_Character_BP_C\nname Argent_1\ncreature 5 6\nteam 1000000001\nsaved_at_bits 1239692066\nclocks 1 9\nlength 4";

    #[test]
    fn a_request_reads_back_whole_and_a_wrong_one_says_why() {
        let r = parse_request(&raw(HEAD, b"\n\nab")).unwrap();
        assert_eq!((r.id.as_str(), r.creature, r.team, r.clocks.as_slice()), ("5-6-77", [5, 6], 1_000_000_001, &[1usize, 9][..]));
        assert_eq!((r.saved_at, r.record.as_slice()), (f32::from_bits(1_239_692_066), &b"\n\nab"[..]));
        for (from, to, says) in [
            ("restore 1", "restore 2", "different versions"),
            ("kind creature", "kind item", "cannot bring back a item"),
            ("creature 5 6", "creature 5", "two numbers"),
            ("length 4", "length 5", "4 bytes, not 5"),
            ("team 1000000001", "team x", "team is not a number"),
        ] {
            let e = parse_request(&raw(&HEAD.replace(from, to), b"abcd")).unwrap_err();
            assert!(e.contains(says), "{from} -> {to}: {e}");
        }
        assert_eq!(request_id(&raw(&HEAD.replace("restore 1", "restore 2"), b"")).as_deref(), Some("5-6-77"));
    }

    #[test]
    fn the_first_spot_is_ahead_of_the_player_and_clear_of_them() {
        let spots = near_spots([100.0, 200.0, 0.0], 90.0, 220.0);
        assert!((spots[0][0] - 100.0).abs() < 0.01 && (spots[0][1] - 420.0).abs() < 0.01, "{:?}", spots[0]);
        assert!(spots.iter().all(|s| (s[0] - 100.0).hypot(s[1] - 200.0) > 219.0));
    }
}
