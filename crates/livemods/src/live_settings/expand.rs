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

#[cfg(test)]
mod tests {
    use super::*;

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
