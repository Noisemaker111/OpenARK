//! Pure INI key aliasing and SingleplayerSetupValues expansion for live server settings.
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
) -> (Vec<(String, Option<usize>, String)>, BTreeMap<String, String>) {
    let mut effective = raw.clone();

    let sp_on = effective
        .get("busesingleplayersettings")
        .map(|s| parse_bool(s))
        .unwrap_or(false);
    for &(k, def) in &[
        ("perlevelstatsmultiplier_dinotamed[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed[8]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_add[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_add[8]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_affinity[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_affinity[8]", "1.0"),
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
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[0]", 1.0, 2.125);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[8]", 1.0, 2.3529413);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[0]", 1.0, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[8]", 1.0, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[0]", 1.0, 2.2727273);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[8]", 1.0, 2.2727273);
        effective.insert("usecorpselifespanmultiplier".into(), "2.0".into());
        effective.insert("allowraiddinofeeding".into(), "True".into());
        effective.insert("ballowunlimitedrespecs".into(), "True".into());
    }

    let mut kv: Vec<(String, Option<usize>, String)> = Vec::with_capacity(effective.len() + 32);
    for (k, v) in &effective {
        if let Some((base, rest)) = k.split_once('[')
            && let Some(idx_s) = rest.strip_suffix(']')
            && let Ok(idx) = idx_s.parse::<usize>()
        {
            kv.push((base.to_string(), Some(idx), v.clone()));
            continue;
        }
        kv.push((k.clone(), None, v.clone()));
    }

    let diff_offset = effective.get("difficultyoffset").and_then(|v| v.parse::<f32>().ok());
    let override_diff = effective.get("overrideofficialdifficulty").and_then(|v| v.parse::<f32>().ok());
    if let Some(max_d) = override_diff.filter(|&x| x > 0.0) {
        let off = diff_offset.unwrap_or(1.0).clamp(0.01, 1.0);
        let val = (off * max_d).max(0.2);
        kv.push(("difficultyvaluemax".into(), None, format!("{max_d}")));
        kv.push(("difficultyvalue".into(), None, format!("{val}")));
        kv.push(("overridedifficultymax".into(), None, format!("{max_d}")));
    }

    let mut add_alias = |src: &str, dst: &str| {
        if let Some(v) = effective.get(src) {
            kv.push((dst.into(), None, v.clone()));
        }
    };
    add_alias("showmapplayerlocation", "bmapplayerlocation");
    add_alias("allowthirdpersonplayer", "bserverallowthirdpersonplayer");
    add_alias("allowthirdpersonplayer", "ballowthirdpersonplayer");
    add_alias("bautopvetimer", "bautopve");
    add_alias("overridestructureplatformprevention", "boveridestructureplatformprevention");
    add_alias("preventspawnanimations", "bdisablespawnanimations");
    add_alias("preventspawnanimations", "bpreventspawnanimations");
    add_alias("ballowunclaimdinos", "ballowunclaimdinosconfig");
    add_alias("dinocountmultiplier", "globaldinocountvalue");
    add_alias("maxstructuresinrange", "themaxstructuresinrange");
    add_alias("maxstructuresinrange", "maxstructuresinrange");
    add_alias("newmaxstructuresinrange", "themaxstructuresinrange");
    add_alias("newmaxstructuresinrange", "maxstructuresinrange");

    if let Some(v) = effective.get("globalvoicechat") {
        let inv = format_bool(!parse_bool(v));
        kv.push(("bproximityvoicechat".into(), None, inv.clone()));
        kv.push(("bserveruselocalizedchat".into(), None, inv));
    }
    if let Some(v) = effective.get("proximitychat") {
        let b = parse_bool(v);
        kv.push(("bproximitychat".into(), None, format_bool(b)));
        if b {
            kv.push(("bserveruselocalizedchat".into(), None, "True".into()));
        }
    }
    if let Some(v) = effective.get("dontalwaysnotifyplayerjoined") {
        kv.push(("balwaysnotifyplayerjoined".into(), None, format_bool(!parse_bool(v))));
    }
    if let Some(v) = effective.get("notributedownloads") {
        let block = parse_bool(v);
        kv.push(("bisarkdownloadsallowed".into(), None, format_bool(!block)));
        if block {
            kv.push(("bpreventdownloadsurvivors".into(), None, "True".into()));
            kv.push(("bpreventdownloaddinos".into(), None, "True".into()));
            kv.push(("bpreventdownloaditems".into(), None, "True".into()));
        }
    }
    if let Some(v) = effective.get("autosaveperiodminutes").and_then(|s| s.parse::<f32>().ok())
        && v > 0.0
    {
        kv.push(("serversaveinterval".into(), None, format!("{}", v * 60.0)));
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
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_add[0]", 0.0) - 1.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_affinity[0]", 0.0) - 1.0).abs() < 1e-4);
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
        let has = |k: &str, v: &str| kv.iter().any(|(a, idx, b)| a == k && idx.is_none() && b == v);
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
