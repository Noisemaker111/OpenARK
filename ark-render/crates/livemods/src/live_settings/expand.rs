//! Pure INI key aliasing and SingleplayerSetupValues expansion for live server settings.
use ark_server_abi::reflect::Setting;
use std::collections::BTreeMap;

pub fn parse_bool(s: &str) -> bool {
    s.eq_ignore_ascii_case("true") || s == "1"
}

pub fn format_bool(b: bool) -> String {
    if b { "True".into() } else { "False".into() }
}

pub fn f32_of(map: &BTreeMap<String, String>, key: &str, def: f32) -> f32 {
    map.get(key).and_then(|s| s.parse::<f32>().ok()).unwrap_or(def)
}

/// Expands ini keys whose names differ from UE4 UProperty names and applies Wildcard's
/// `AShooterGameMode::SingleplayerSetupValues` (`00cc46f0`) multipliers when enabled.
pub fn expand_kv_for_engine(
    raw: &BTreeMap<String, String>,
) -> (Vec<Setting>, BTreeMap<String, String>) {
    let mut effective = raw.clone();

    let sp_on = effective
        .get("busesingleplayersettings")
        .map(|s| parse_bool(s))
        .unwrap_or(false);
    // What `AShooterGameMode`'s constructor starts these with: a file that leaves them out changes no creature.
    for &(k, def) in &[
        ("perlevelstatsmultiplier_dinotamed[0]", "0.2"),
        ("perlevelstatsmultiplier_dinotamed[8]", "0.17"),
        ("perlevelstatsmultiplier_dinotamed_add[0]", "0.14"),
        ("perlevelstatsmultiplier_dinotamed_add[8]", "0.14"),
        ("perlevelstatsmultiplier_dinotamed_affinity[0]", "0.44"),
        ("perlevelstatsmultiplier_dinotamed_affinity[8]", "0.44"),
        ("usecorpselifespanmultiplier", "1.0"),
        ("allowraiddinofeeding", "False"),
    ] {
        effective.entry(k.into()).or_insert_with(|| def.into());
    }
    if sp_on {
        let mul = |map: &mut BTreeMap<String, String>, key: &str, def: f32, factor: f32| {
            let base = map.get(key).and_then(|v| v.parse::<f32>().ok()).unwrap_or(def);
            map.insert(key.into(), format!("{}", base * factor));
        };
        mul(&mut effective, "tamingspeedmultiplier", 1.0, 2.5);
        mul(&mut effective, "matingintervalmultiplier", 1.0, 0.15);
        mul(&mut effective, "egghatchspeedmultiplier", 1.0, 9.0);
        mul(&mut effective, "babymaturespeedmultiplier", 1.0, 35.0);
        mul(&mut effective, "babycuddleintervalmultiplier", 1.0, 0.17);
        mul(&mut effective, "cropgrowthspeedmultiplier", 1.0, 4.0);
        mul(&mut effective, "raiddinocharacterfooddrainmultiplier", 1.0, 0.4);
        mul(&mut effective, "hairgrowthspeedmultiplier", 1.0, 0.7);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[0]", 0.2, 2.125);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[8]", 0.17, 2.3529413);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[0]", 0.14, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[8]", 0.14, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[0]", 0.44, 2.2727273);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[8]", 0.44, 2.2727273);
        effective.insert("usecorpselifespanmultiplier".into(), "2.0".into());
        effective.insert("allowraiddinofeeding".into(), "True".into());
        effective.insert("ballowunlimitedrespecs".into(), "True".into());
    }

    let mut kv: Vec<Setting> = Vec::with_capacity(effective.len() + 32);
    for (k, v) in &effective {
        let indexed = k.split_once('[').and_then(|(base, rest)| Some((base, rest.strip_suffix(']')?.parse().ok()?)));
        let (prop, index) = indexed.map_or((k.as_str(), None), |(base, i)| (base, Some(i)));
        kv.push(Setting { prop: prop.to_string(), index, value: v.clone(), from: k.clone() });
    }
    // A setting whose property has another name, or that the engine works out from it.
    let mut derived = |from: &str, prop: &str, value: String| {
        kv.push(Setting { prop: prop.to_string(), index: None, value, from: from.to_string() });
    };

    let diff_offset = effective.get("difficultyoffset").and_then(|v| v.parse::<f32>().ok());
    let override_diff = effective.get("overrideofficialdifficulty").and_then(|v| v.parse::<f32>().ok());
    if let Some(max_d) = override_diff.filter(|&x| x > 0.0) {
        let off = diff_offset.unwrap_or(1.0).clamp(0.01, 1.0);
        let val = (off * max_d).max(0.2);
        derived("overrideofficialdifficulty", "difficultyvaluemax", format!("{max_d}"));
        derived("difficultyoffset", "difficultyvalue", format!("{val}"));
        derived("overrideofficialdifficulty", "overridedifficultymax", format!("{max_d}"));
    }

    for (src, dst) in [
        ("showmapplayerlocation", "bmapplayerlocation"),
        ("allowthirdpersonplayer", "bserverallowthirdpersonplayer"),
        ("allowthirdpersonplayer", "ballowthirdpersonplayer"),
        ("bautopvetimer", "bautopve"),
        ("overridestructureplatformprevention", "boveridestructureplatformprevention"),
        ("preventspawnanimations", "bdisablespawnanimations"),
        ("preventspawnanimations", "bpreventspawnanimations"),
        ("ballowunclaimdinos", "ballowunclaimdinosconfig"),
        ("dinocountmultiplier", "globaldinocountvalue"),
        ("maxstructuresinrange", "themaxstructuresinrange"),
        ("maxstructuresinrange", "maxstructuresinrange"),
        ("newmaxstructuresinrange", "themaxstructuresinrange"),
        ("newmaxstructuresinrange", "maxstructuresinrange"),
    ] {
        if let Some(v) = effective.get(src) {
            derived(src, dst, v.clone());
        }
    }

    if let Some(v) = effective.get("globalvoicechat") {
        let inv = format_bool(!parse_bool(v));
        derived("globalvoicechat", "bproximityvoicechat", inv.clone());
        derived("globalvoicechat", "bserveruselocalizedchat", inv);
    }
    if let Some(v) = effective.get("proximitychat") {
        let b = parse_bool(v);
        derived("proximitychat", "bproximitychat", format_bool(b));
        if b {
            derived("proximitychat", "bserveruselocalizedchat", "True".into());
        }
    }
    if let Some(v) = effective.get("dontalwaysnotifyplayerjoined") {
        derived("dontalwaysnotifyplayerjoined", "balwaysnotifyplayerjoined", format_bool(!parse_bool(v)));
    }
    if let Some(v) = effective.get("notributedownloads") {
        let block = parse_bool(v);
        derived("notributedownloads", "bisarkdownloadsallowed", format_bool(!block));
        if block {
            for prop in ["bpreventdownloadsurvivors", "bpreventdownloaddinos", "bpreventdownloaditems"] {
                derived("notributedownloads", prop, "True".into());
            }
        }
    }
    if let Some(v) = effective.get("autosaveperiodminutes").and_then(|s| s.parse::<f32>().ok())
        && v > 0.0
    {
        derived("autosaveperiodminutes", "serversaveinterval", format!("{}", v * 60.0));
    }

    (kv, effective)
}

/// The hidden-engram list in a raw (lower-cased key) `live-settings.kv` map. `None` when the key
/// is absent (a panel that predates it: leave the map as it is); `none` is the explicit empty list.
fn hidden_engram_list(raw: &BTreeMap<String, String>) -> Option<Vec<String>> {
    let key = ark_contracts::paths::LIVE_HIDDEN_ENGRAMS_KEY.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for name in raw.get(&key)?.split(',') {
        let name = name.trim();
        if !name.is_empty() && !name.eq_ignore_ascii_case("none") && !out.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            out.push(name.to_string());
        }
    }
    Some(out)
}

/// What a `live-settings.kv` change asks for: `(hide, unhide)`, or `None` when there is nothing to
/// do. The first read after boot or a livemods swap re-asserts the whole list.
pub fn hidden_engram_change(
    prev: Option<&BTreeMap<String, String>>,
    now: &BTreeMap<String, String>,
) -> Option<(Vec<String>, Vec<String>)> {
    let now_list = hidden_engram_list(now)?;
    let prev_list = prev.and_then(hidden_engram_list).unwrap_or_default();
    if prev.is_some_and(|p| hidden_engram_list(p).as_ref() == Some(&now_list)) || (prev_list.is_empty() && now_list.is_empty()) {
        return None;
    }
    let unhide = prev_list.into_iter().filter(|p| !now_list.iter().any(|n| n.eq_ignore_ascii_case(p))).collect();
    Some((now_list, unhide))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_engram_change_tracks_adds_and_removals() {
        let key = ark_contracts::paths::LIVE_HIDDEN_ENGRAMS_KEY.to_ascii_lowercase();
        let kv = |v: &str| BTreeMap::from([(key.clone(), v.to_string())]);
        let empty = BTreeMap::new();

        // Boot with nothing configured: no work.
        assert_eq!(hidden_engram_change(None, &empty), None);
        // Boot with a list: re-assert all of it (dedup, trims, keeps case).
        let a = kv("EngramEntry_WoodWall_C, EngramEntry_StoneWall_C,engramentry_woodwall_c,");
        let (hide, unhide) = hidden_engram_change(None, &a).unwrap();
        assert_eq!(hide, vec!["EngramEntry_WoodWall_C", "EngramEntry_StoneWall_C"]);
        assert!(unhide.is_empty());
        // Unchanged list: no work.
        assert_eq!(hidden_engram_change(Some(&a), &a), None);
        // One removed: hide the rest, un-hide the removed one.
        let b = kv("EngramEntry_StoneWall_C");
        assert_eq!(
            hidden_engram_change(Some(&a), &b),
            Some((vec!["EngramEntry_StoneWall_C".to_string()], vec!["EngramEntry_WoodWall_C".to_string()]))
        );
        // Setting switched off (`none`): un-hide everything that was hidden live.
        assert_eq!(
            hidden_engram_change(Some(&b), &kv("none")),
            Some((vec![], vec!["EngramEntry_StoneWall_C".to_string()]))
        );
        // Key gone (a panel that predates it rewrote the file): leave the map alone.
        assert_eq!(hidden_engram_change(Some(&b), &empty), None);
        // Gone, then back: re-assert the list (nothing to un-hide).
        assert_eq!(hidden_engram_change(Some(&empty), &b), Some((vec!["EngramEntry_StoneWall_C".to_string()], vec![])));
    }

    #[test]
    fn singleplayer_expansion_is_exact_and_reversible() {
        let mut base = BTreeMap::new();
        base.insert("busesingleplayersettings".into(), "True".into());
        base.insert("tamingspeedmultiplier".into(), "2.0".into());
        base.insert("babymaturespeedmultiplier".into(), "2.0".into());
        base.insert("babycuddleintervalmultiplier".into(), "1.0".into());
        base.insert("cropgrowthspeedmultiplier".into(), "2.0".into());
        base.insert("perlevelstatsmultiplier_dinotamed[0]".into(), "1.0".into());

        let (_kv, eff) = expand_kv_for_engine(&base);
        assert!((f32_of(&eff, "tamingspeedmultiplier", 0.0) - 5.0).abs() < 1e-4);
        assert!((f32_of(&eff, "babymaturespeedmultiplier", 0.0) - 70.0).abs() < 1e-3);
        assert!((f32_of(&eff, "babycuddleintervalmultiplier", 0.0) - 0.17).abs() < 1e-4);
        assert!((f32_of(&eff, "cropgrowthspeedmultiplier", 0.0) - 8.0).abs() < 1e-4);
        assert!((f32_of(&eff, "perlevelstatsmultiplier_dinotamed[0]", 0.0) - 2.125).abs() < 1e-4);
        assert_eq!(eff.get("allowraiddinofeeding").map(String::as_str), Some("True"));
        assert_eq!(eff.get("ballowunlimitedrespecs").map(String::as_str), Some("True"));

        base.insert("busesingleplayersettings".into(), "False".into());
        let (_kv2, eff2) = expand_kv_for_engine(&base);
        assert!((f32_of(&eff2, "tamingspeedmultiplier", 0.0) - 2.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "babymaturespeedmultiplier", 0.0) - 2.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_add[0]", 0.0) - 0.14).abs() < 1e-4);
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_affinity[0]", 0.0) - 0.44).abs() < 1e-4);
    }

    #[test]
    fn aliases_expand_to_internal_uproperty_names() {
        let mut raw = BTreeMap::new();
        raw.insert("showmapplayerlocation".into(), "True".into());
        raw.insert("allowthirdpersonplayer".into(), "False".into());
        raw.insert("overridestructureplatformprevention".into(), "True".into());
        raw.insert("globalvoicechat".into(), "True".into());
        raw.insert("dontalwaysnotifyplayerjoined".into(), "True".into());
        raw.insert("autosaveperiodminutes".into(), "10.0".into());
        raw.insert("overrideofficialdifficulty".into(), "5.0".into());
        raw.insert("difficultyoffset".into(), "1.0".into());

        let (kv, _) = expand_kv_for_engine(&raw);
        let has = |k: &str, v: &str| kv.iter().any(|s| s.prop == k && s.index.is_none() && s.value == v);
        assert!(has("bmapplayerlocation", "True"));
        assert!(has("bserverallowthirdpersonplayer", "False"));
        assert!(has("ballowthirdpersonplayer", "False"));
        assert!(has("boveridestructureplatformprevention", "True"));
        assert!(has("bproximityvoicechat", "False"));
        assert!(has("balwaysnotifyplayerjoined", "False"));
        assert!(has("serversaveinterval", "600"));
        assert!(has("difficultyvaluemax", "5"));
        assert!(has("difficultyvalue", "5"));
    }
}
