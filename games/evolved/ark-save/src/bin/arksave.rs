//! `arksave`: read, write and compare ASE world saves (Stage 88).
//!   arksave stats <file.ark>           version, objects, names, sections, top classes
//!   arksave survivors <file.ark> [--status]  saved survivor links and optional status values
//!   arksave roundtrip <file.ark>       read then write; proves the bytes come back identical
//!   arksave diff <a.ark> <b.ark>       object-by-object, property-by-property differences
//!   arksave dinos <file.ark> [filter]  every dino (DinoID1:DinoID2, class, name, tamer, location); filter = a:b or text
use std::time::Instant;

fn load(path: &str) -> Result<(Vec<u8>, ark_save::Save, f64), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let t = Instant::now();
    let save = ark_save::read(&bytes).map_err(|e| format!("{path}: {e}"))?;
    Ok((bytes, save, t.elapsed().as_secs_f64() * 1000.0))
}

fn stats(path: &str) -> Result<(), String> {
    let (bytes, s, ms) = load(path)?;
    println!("{path}: {} B, version {}, read in {ms:.0} ms", bytes.len(), s.version);
    println!("  game time {:.1} s, save count {}", s.game_time, s.save_count);
    println!("  {} objects, {} names, {} data files, {} embedded, hibernation {} B", s.objects.len(), s.names.len(), s.data_files.len(), s.embedded.len(), s.hibernation.len());
    let mut by: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for o in &s.objects {
        *by.entry(s.name(o.class)).or_default() += 1;
    }
    let mut top: Vec<_> = by.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (c, n) in top.iter().take(15) {
        println!("  {n:>7}  {c}");
    }
    Ok(())
}

fn roundtrip(path: &str) -> Result<(), String> {
    let (bytes, s, read_ms) = load(path)?;
    let t = Instant::now();
    let out = ark_save::write(&s);
    let write_ms = t.elapsed().as_secs_f64() * 1000.0;
    let first_diff = bytes.iter().zip(&out).position(|(a, b)| a != b);
    if out.len() == bytes.len() && first_diff.is_none() {
        println!("{path}: identical after read + write ({} B, {} objects; read {read_ms:.0} ms, write {write_ms:.0} ms)", out.len(), s.objects.len());
        Ok(())
    } else {
        Err(format!("{path}: write differs: {} B -> {} B, first difference at byte {}", bytes.len(), out.len(), first_diff.unwrap_or(bytes.len().min(out.len()))))
    }
}

fn diff(a: &str, b: &str) -> Result<(), String> {
    let (_, sa, _) = load(a)?;
    let (_, sb, _) = load(b)?;
    let r = ark_save::diff::diff(&sa, &sb);
    println!("objects {} -> {}; matched {}, only in a {}, only in b {}, changed {}", r.objects.0, r.objects.1, r.matched, r.only_a, r.only_b, r.changed);
    for h in &r.header {
        println!("  header: {h}");
    }
    for (c, x, y) in r.class_counts.iter().take(20) {
        println!("  count {c}: {x} -> {y}");
    }
    for (p, n) in r.changed_props.iter().take(30) {
        println!("  changed {p}: {n}");
    }
    println!("{}", if r.identical() { "identical" } else { "different" });
    Ok(())
}

/// One line per dino matching `filter` (ids `a:b`, or text in class/name/tamer); all with no filter.
fn dinos(path: &str, filter: Option<&str>) -> Result<(), String> {
    let (_, s, ms) = load(path)?;
    let all = ark_save::dinos::dinos(&s);
    let hits: Vec<_> = all.iter().filter(|d| filter.is_none_or(|f| ark_save::dinos::matches(d, f))).collect();
    println!("{path}: {} of {} dinos match{} (read in {ms:.0} ms, game time {:.0} s)", hits.len(), all.len(), filter.map(|f| format!(" {f:?}")).unwrap_or_default(), s.game_time);
    for d in hits.iter().take(200) {
        let at = d.location.map(|l| format!(" at {:.0},{:.0},{:.0}", l[0], l[1], l[2])).unwrap_or_default();
        let who = if d.tamer.is_empty() { "wild".to_string() } else { format!("tamed by {} (team {})", d.tamer, d.team) };
        println!("  {}  {}{}  {who}{at}", d.ids, d.class, if d.name.is_empty() { String::new() } else { format!(" \"{}\"", d.name) });
    }
    Ok(())
}

fn survivors(path: &str, status: bool) -> Result<(), String> {
    use ark_save::value::{decode, ObjRef, Value};
    let (_, save, _) = load(path)?;
    let mut children = std::collections::HashMap::<_, Vec<usize>>::new();
    if status {
        for (id, component) in save.objects.iter().enumerate() {
            if let Some(outer) = component.names.get(1..)
                && !outer.is_empty() && save.name(component.class).contains("StatusComponent")
            {
                children.entry(outer).or_default().push(id);
            }
        }
    }
    for (index, obj) in save.objects.iter().enumerate() {
        let class = save.name(obj.class);
        if !class.starts_with("PlayerPawn") { continue; }
        print!("{index} {class} {:?}", obj.location);
        for p in &obj.properties {
            let name = save.name(p.name);
            if matches!(name.as_str(), "LinkedPlayerDataID" | "bIsSleeping" | "bIsDead" | "bIsConnected" | "MyInventoryComponent" | "bIsCorpse" | "DeathTime" | "bIsUnconscious") {
                print!(" {name}={:?}", ark_save::value::decode(&save, p));
            }
        }
        println!();
        if !status { continue; }
        let linked = obj.properties.iter().find_map(|p| match save.name(p.name).as_str() {
            "MyCharacterStatusComponent" => match decode(&save, p) {
                Value::Object(ObjRef::Index(id)) => usize::try_from(id).ok(),
                _ => None,
            },
            _ => None,
        });
        let by_name = children.get(&obj.names[..]).into_iter().flatten().copied();
        for id in linked.into_iter().chain(by_name.filter(|&i| Some(i) != linked)) {
            let Some(component) = save.objects.get(id) else { continue };
            let kind = save.name(component.class);
            print!("  {id} {kind} linked={}", Some(id) == linked);
            for p in &component.properties {
                let name = save.name(p.name);
                if matches!(name.as_str(), "CurrentStatusValues" | "ReplicatedCurrentStatusValues"
                    | "NumberOfLevelUpPointsApplied" | "ExtraCharacterLevel" | "bReplicateGlobalStatusValues") {
                    print!(" {name}[{}]={:?}", p.index, decode(&save, p));
                }
            }
            println!();
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["stats", f] => stats(f),
        ["survivors", f] => survivors(f, false),
        ["survivors", f, "--status"] => survivors(f, true),
        ["roundtrip", f] => roundtrip(f),
        ["diff", a, b] => diff(a, b),
        ["dinos", f] => dinos(f, None),
        ["dinos", f, filter] => dinos(f, Some(filter)),
        _ => Err("usage: arksave survivors <file.ark> [--status] | stats <file.ark> | roundtrip <file.ark> | diff <a.ark> <b.ark> | dinos <file.ark> [<id1:id2>|<text>]".into()),
    };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
