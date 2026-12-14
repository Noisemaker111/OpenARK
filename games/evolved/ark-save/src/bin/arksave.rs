//! `arksave`: read, write and compare ASE world saves (Stage 88).
//!   arksave stats <file.ark>           version, objects, names, sections, top classes
//!   arksave classes <file.ark> [text] every class with its object count (names containing text)
//!   arksave roundtrip <file.ark>       read then write; proves the bytes come back identical
//!   arksave diff <a.ark> <b.ark> [--all]  object-by-object, property-by-property differences
//!                                      (top 20 classes and 30 properties; --all prints every one)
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

fn classes(path: &str, text: Option<&str>) -> Result<(), String> {
    let (_, s, _) = load(path)?;
    let mut by: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for o in &s.objects {
        *by.entry(s.name(o.class)).or_default() += 1;
    }
    let want = text.map(str::to_lowercase);
    for (c, n) in by.iter().filter(|(c, _)| want.as_ref().is_none_or(|w| c.to_lowercase().contains(w))) {
        println!("{n:>7}  {c}");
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

fn diff(a: &str, b: &str, all: bool) -> Result<(), String> {
    let (classes, props) = if all { (usize::MAX, usize::MAX) } else { (20, 30) };
    let (_, sa, _) = load(a)?;
    let (_, sb, _) = load(b)?;
    let r = ark_save::diff::diff(&sa, &sb);
    println!("objects {} -> {}; matched {}, only in a {}, only in b {}, changed {}", r.objects.0, r.objects.1, r.matched, r.only_a, r.only_b, r.changed);
    for h in &r.header {
        println!("  header: {h}");
    }
    for (c, x, y) in r.class_counts.iter().take(classes) {
        println!("  count {c}: {x} -> {y}");
    }
    for (p, n) in r.changed_props.iter().take(props) {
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["stats", f] => stats(f),
        ["roundtrip", f] => roundtrip(f),
        ["classes", f] => classes(f, None),
        ["classes", f, t] => classes(f, Some(t)),
        ["diff", a, b] => diff(a, b, false),
        ["diff", a, b, "--all"] => diff(a, b, true),
        ["dinos", f] => dinos(f, None),
        ["dinos", f, filter] => dinos(f, Some(filter)),
        _ => Err("usage: arksave stats <file.ark> | classes <file.ark> [text] | roundtrip <file.ark> | diff <a.ark> <b.ark> [--all] | dinos <file.ark> [<id1:id2>|<text>]".into()),
    };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
