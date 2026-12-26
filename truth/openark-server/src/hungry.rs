//! Leaves a wild creature of a saved world with little in its stomach. Asleep, it only eats what it has room for, and stock's own
//! `SetStatOnTarget` says nothing when the crosshair is beside the creature: two worlds were kept with a dodo that was full.
use ark_save::value::{ObjRef, Value, decode};
use std::path::Path;

/// Where `EPrimalCharacterStatusValue` has food.
const FOOD: i32 = 4;

/// Every byte but those four stays as the server saved it.
pub fn hungry(from: &Path, id: &str, food: f32, to: &Path) -> Result<String, String> {
    let bytes = std::fs::read(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut save = ark_save::read(&bytes)?;
    if ark_save::write(&save) != bytes { return Err(format!("{}: is not written back as it was", from.display())); }
    let mut wanted = Vec::new();
    for o in &save.objects {
        let said = |name: &str| o.properties.iter().find(|p| save.name(p.name) == name).map(|p| decode(&save, p));
        let (Some(Value::UInt(a)), Some(Value::UInt(b))) = (said("DinoID1"), said("DinoID2")) else { continue };
        if format!("{a}:{b}") != id { continue }
        if said("TamingTeamID").is_some() || said("TamerString").is_some() { return Err(format!("{id} is not wild")); }
        if let Some(Value::Object(ObjRef::Index(status))) = said("MyCharacterStatusComponent") { wanted.push(status as usize); }
    }
    let [status] = wanted[..] else { return Err(format!("{} creatures called {id} have a stomach", wanted.len())) };
    let at = save.objects.get(status).and_then(|s| s.properties.iter().position(|p| save.name(p.name) == "CurrentStatusValues" && p.index == FOOD))
        .ok_or_else(|| format!("what {id} has eaten is not in the save"))?;
    let Value::Float(had) = decode(&save, &save.objects[status].properties[at]) else { return Err("food is not a number".into()) };
    save.objects[status].properties[at].value = food.to_le_bytes().to_vec();
    let out = ark_save::write(&save);
    let moved = out.iter().zip(&bytes).filter(|(a, b)| a != b).count();
    if out.len() != bytes.len() || moved > 4 { return Err(format!("{moved} bytes changed, not one number")); }
    std::fs::write(to, out).map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(format!("{id} had {had} food and has {food}"))
}
