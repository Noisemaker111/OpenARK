//! The Analytics page's data: what players do on each map (the lines livemods writes to
//! `maps/<map>/analytics/<UTC day>.jsonl`, crates/livemods/src/analytics.rs) and how the
//! game ran for them (the timeline the client DLL posts to `/api/client-timeline`,
//! crates/ark-render/src/report.rs), folded into one answer per request.

use crate::bob;
use crate::config::Config;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Map units per degree of latitude/longitude (the game's map screen), per map.
fn scale(map: &str) -> f64 {
    match map {
        "Ragnarok" => 13100.0,
        "Extinction" => 6850.0,
        "Genesis" => 10500.0,
        "Gen2" => 14500.0,
        "Valguero_P" => 8160.0,
        "CrystalIsles" => 16000.0,
        "LostIsland" => 15300.0,
        "Fjordur" => 7141.0,
        _ => 8000.0,
    }
}

fn latlon(map: &str, x: f64, y: f64) -> (f64, f64) {
    let s = scale(map);
    (50.0 + y / s, 50.0 + x / s)
}

pub fn client_sessions_dir(c: &Config) -> PathBuf {
    c.ark_dir.join("client-sessions")
}

/// Days `YYYY-MM-DD` from `days` ago through today (UTC), oldest first.
fn day_names(days: u32, now_ms: u64) -> Vec<String> {
    (0..days as u64).rev().map(|d| utc_day(now_ms.saturating_sub(d * 86_400_000))).collect()
}

fn utc_day(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

fn read_lines(dir: &Path, days: &[String]) -> Vec<Value> {
    let mut out = vec![];
    for d in days {
        let Ok(text) = std::fs::read_to_string(dir.join(format!("{d}.jsonl"))) else { continue };
        out.extend(text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()));
    }
    out
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}
fn n(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

#[derive(Default)]
struct PlayerAgg {
    secs: f64,
    maps: BTreeMap<String, f64>,
    level: i64,
    kills: BTreeMap<(String, bool), (u64, i64)>,
    deaths: Vec<Value>,
    tames: Vec<Value>,
    tame_deaths: Vec<Value>,
    engrams: Vec<Value>,
    levelups: BTreeMap<String, u64>,
    crafts: BTreeMap<String, u64>,
    builds: BTreeMap<String, u64>,
    harvests: BTreeMap<String, u64>,
    dmg_out: BTreeMap<(String, String), (u64, f64)>,
    dmg_in: BTreeMap<String, (u64, f64)>,
    rides: BTreeMap<String, f64>,
}

struct Open {
    map: String,
    start: u64,
    last: u64,
    ride: String,
}

/// Everything the page shows for the last `days` days. `testmap` reads one testmap's
/// folder instead of the cluster's maps (for checking the taps without real players).
pub fn build(c: &Config, days: u32, testmap: Option<&str>) -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let dayv = day_names(days.clamp(1, 366), now);
    let cluster: Vec<(String, String)> = c.cluster_maps().into_iter().map(|m| (m.map, m.title)).collect();
    let sources: Vec<(String, PathBuf)> = match testmap {
        Some(t) => vec![("TheIsland".into(), c.ark_dir.join("testmaps").join(t).join("state/analytics"))],
        None => cluster.iter().map(|(m, _)| (m.clone(), c.ark_dir.join("maps").join(m).join("analytics"))).collect(),
    };

    let mut players: BTreeMap<String, PlayerAgg> = BTreeMap::new();
    let mut sessions: Vec<Value> = vec![];
    let mut heat: BTreeMap<String, HashMap<(i64, i64), u64>> = BTreeMap::new();
    let mut trail: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut recent: Vec<Value> = vec![];
    let mut cost: Vec<Value> = vec![];
    let mut probe: Vec<Value> = vec![];
    let mut visited_maps: BTreeSet<String> = BTreeSet::new();

    for (map, dir) in &sources {
        let lines = read_lines(dir, &dayv);
        let mut open: HashMap<String, Open> = HashMap::new();
        let mut last_cost: Option<Value> = None;
        let close = |p: &str, o: Open, end: u64, sessions: &mut Vec<Value>, players: &mut BTreeMap<String, PlayerAgg>| {
            let secs = end.saturating_sub(o.start) as f64 / 1000.0;
            let a = players.entry(p.to_string()).or_default();
            a.secs += secs;
            *a.maps.entry(o.map.clone()).or_default() += secs;
            sessions.push(json!({ "p": p, "map": o.map, "start": o.start, "end": end, "secs": secs.round() }));
        };
        for v in &lines {
            let t = n(v, "t") as u64;
            let k = s(v, "k");
            let p = s(v, "p").to_string();
            match k {
                "join" => {
                    if let Some(o) = open.remove(&p) {
                        let end = o.last;
                        close(&p, o, end, &mut sessions, &mut players);
                    }
                    open.insert(p.clone(), Open { map: map.clone(), start: t, last: t, ride: String::new() });
                    visited_maps.insert(map.clone());
                }
                "leave" => {
                    if let Some(o) = open.remove(&p) {
                        close(&p, o, t, &mut sessions, &mut players);
                    }
                }
                "pos" => {
                    let o = open.entry(p.clone()).or_insert_with(|| Open { map: map.clone(), start: t, last: t, ride: String::new() });
                    if !o.ride.is_empty() {
                        *players.entry(p.clone()).or_default().rides.entry(o.ride.clone()).or_default() += (t.saturating_sub(o.last)) as f64 / 1000.0;
                    }
                    o.last = t;
                    o.ride = s(v, "ride").to_string();
                    let (lat, lon) = latlon(map, n(v, "x"), n(v, "y"));
                    *heat.entry(map.clone()).or_default().entry(((lat / 2.0).floor() as i64, (lon / 2.0).floor() as i64)).or_default() += 1;
                    trail.entry(p.clone()).or_default().push(json!({ "t": t, "map": map, "lat": (lat * 10.0).round() / 10.0, "lon": (lon * 10.0).round() / 10.0, "ride": s(v, "ride") }));
                    let a = players.entry(p.clone()).or_default();
                    a.level = a.level.max(n(v, "l") as i64);
                }
                "lvl" => {
                    let a = players.entry(p.clone()).or_default();
                    a.level = a.level.max(n(v, "l") as i64);
                    recent.push(json!({ "t": t, "map": map, "p": p, "what": format!("reached level {}", n(v, "l")) }));
                }
                "death" | "kill" | "tame" | "tamedeath" | "probe_death" => {
                    let mut e = v.as_object().cloned().unwrap_or_default();
                    e.insert("map".into(), json!(map));
                    if v.get("x").is_some() {
                        let (lat, lon) = latlon(map, n(v, "x"), n(v, "y"));
                        e.insert("lat".into(), json!((lat * 10.0).round() / 10.0));
                        e.insert("lon".into(), json!((lon * 10.0).round() / 10.0));
                    }
                    let e = Value::Object(e);
                    match k {
                        "probe_death" => probe.push(e),
                        "death" => {
                            recent.push(json!({ "t": t, "map": map, "p": p, "what": format!("died to {} ({})", s(v, "by"), s(v, "w")) }));
                            players.entry(p.clone()).or_default().deaths.push(e);
                        }
                        "kill" => {
                            let a = players.entry(p.clone()).or_default();
                            let k = a.kills.entry((s(v, "v").to_string(), v.get("wild").and_then(Value::as_bool).unwrap_or(true))).or_default();
                            k.0 += 1;
                            k.1 = k.1.max(n(v, "l") as i64);
                        }
                        "tame" => {
                            recent.push(json!({ "t": t, "map": map, "p": p, "what": format!("tamed a level {} {}", n(v, "l"), s(v, "c")) }));
                            players.entry(p.clone()).or_default().tames.push(e);
                        }
                        _ => {
                            recent.push(json!({ "t": t, "map": map, "p": p, "what": format!("lost {} (level {}) to {}", s(v, "c"), n(v, "l"), s(v, "by")) }));
                            players.entry(p.clone()).or_default().tame_deaths.push(e);
                        }
                    }
                }
                "engram" => {
                    recent.push(json!({ "t": t, "map": map, "p": p, "what": format!("learned {}", s(v, "c")) }));
                    players.entry(p.clone()).or_default().engrams.push(json!({ "t": t, "c": s(v, "c") }));
                }
                "levelup" => {
                    let key = if s(v, "on") == "self" { s(v, "stat").to_string() } else { format!("creature {}", s(v, "stat")) };
                    *players.entry(p.clone()).or_default().levelups.entry(key).or_default() += 1;
                }
                "ride" => {}
                "craft" | "build" | "harvest" => {
                    let a = players.entry(p.clone()).or_default();
                    let m = match k {
                        "craft" => &mut a.crafts,
                        "build" => &mut a.builds,
                        _ => &mut a.harvests,
                    };
                    *m.entry(s(v, "a").to_string()).or_default() += n(v, "n") as u64;
                }
                "dmg_out" => {
                    let e = players.entry(p.clone()).or_default().dmg_out.entry((s(v, "a").to_string(), s(v, "b").to_string())).or_default();
                    e.0 += n(v, "n") as u64;
                    e.1 += n(v, "v");
                }
                "dmg_in" => {
                    let e = players.entry(p.clone()).or_default().dmg_in.entry(s(v, "a").to_string()).or_default();
                    e.0 += n(v, "n") as u64;
                    e.1 += n(v, "v");
                }
                "probe_dmg" => probe.push(json!({ "k": "probe_dmg", "map": map, "by": s(v, "a"), "v": s(v, "b"), "n": n(v, "n"), "dmg": n(v, "v") })),
                "cost" => last_cost = Some(v.clone()),
                _ => {}
            }
        }
        for (p, o) in open.drain() {
            let end = o.last;
            close(&p, o, end, &mut sessions, &mut players);
        }
        if let Some(v) = last_cost {
            cost.push(json!({ "map": map, "t": n(&v, "t"), "us_per_min": n(&v, "us"), "taps_per_min": n(&v, "taps"), "players": n(&v, "players") }));
        }
    }
    sessions.sort_by_key(|v| v["start"].as_u64().unwrap_or(0));
    recent.sort_by_key(|v| std::cmp::Reverse(v["t"].as_u64().unwrap_or(0)));
    recent.truncate(150);
    probe.truncate(200);

    let sorted = |m: &BTreeMap<String, u64>| -> Value {
        let mut v: Vec<_> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        Value::Array(v.into_iter().map(|(k, c)| json!({ "name": k, "n": c })).collect())
    };
    let mut per: Map<String, Value> = Map::new();
    let (mut tamed_any, mut killed_any, mut crafted_any, mut learned_any, mut leveled_any): (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) =
        Default::default();
    for (p, a) in &players {
        tamed_any.extend(a.tames.iter().map(|t| s(t, "c").to_string()));
        killed_any.extend(a.kills.keys().map(|(v, _)| v.clone()));
        crafted_any.extend(a.crafts.keys().cloned());
        crafted_any.extend(a.builds.keys().cloned());
        learned_any.extend(a.engrams.iter().map(|e| s(e, "c").to_string()));
        leveled_any.extend(a.levelups.keys().cloned());
        let mut dmg_out: Vec<_> = a.dmg_out.iter().map(|((w, t), (h, v))| json!({ "weapon": w, "target": t, "hits": h, "dmg": v.round() })).collect();
        dmg_out.sort_by(|x, y| y["dmg"].as_f64().partial_cmp(&x["dmg"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
        let mut dmg_in: Vec<_> = a.dmg_in.iter().map(|(w, (h, v))| json!({ "from": w, "hits": h, "dmg": v.round() })).collect();
        dmg_in.sort_by(|x, y| y["dmg"].as_f64().partial_cmp(&x["dmg"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
        let mut kills: Vec<_> = a.kills.iter().map(|((v, wild), (c, l))| json!({ "name": v, "wild": wild, "n": c, "max_level": l })).collect();
        kills.sort_by_key(|k| std::cmp::Reverse(k["n"].as_u64().unwrap_or(0)));
        let rides: BTreeMap<String, u64> = a.rides.iter().map(|(k, v)| (k.clone(), v.round() as u64)).collect();
        let maps: BTreeMap<String, u64> = a.maps.iter().map(|(k, v)| (k.clone(), v.round() as u64)).collect();
        per.insert(
            p.clone(),
            json!({
                "secs": a.secs.round(), "level": a.level, "maps": maps, "kills": kills, "deaths": a.deaths, "tames": a.tames,
                "tame_deaths": a.tame_deaths, "engrams": a.engrams, "levelups": sorted(&a.levelups), "crafts": sorted(&a.crafts),
                "builds": sorted(&a.builds), "harvests": sorted(&a.harvests), "dmg_out": dmg_out, "dmg_in": dmg_in, "rides": sorted(&rides),
            }),
        );
    }

    let creatures: Vec<&str> = bob::creatures().iter().map(|c| c.name.as_str()).collect();
    let engrams: Vec<&str> = bob::recipes().iter().filter(|r| r.ep > 0).map(|r| r.name.as_str()).collect();
    let items: Vec<&str> = bob::recipes().iter().map(|r| r.name.as_str()).collect();
    let missing = |all: &[&str], have: &BTreeSet<String>| -> Vec<String> {
        let have: BTreeSet<String> = have.iter().map(|h| h.to_lowercase()).collect();
        all.iter().filter(|x| !have.contains(&x.to_lowercase())).map(|x| x.to_string()).collect()
    };
    let stats = ["Health", "Stamina", "Oxygen", "Food", "Water", "Weight", "Melee", "Speed", "Fortitude", "Crafting"];
    let heat_v: Map<String, Value> = heat
        .into_iter()
        .map(|(m, cells)| {
            let total = cells.len();
            (m, json!({ "cells": cells.into_iter().map(|((a, b), c)| json!([a * 2, b * 2, c])).collect::<Vec<_>>(), "visited_cells": total }))
        })
        .collect();
    let trail_v: Map<String, Value> = trail
        .into_iter()
        .map(|(p, mut v)| {
            let len = v.len();
            if len > 2000 {
                v.drain(..len - 2000);
            }
            (p, Value::Array(v))
        })
        .collect();

    json!({
        "days": dayv.len(),
        "maps": cluster.iter().map(|(m, t)| json!({ "map": m, "title": t })).collect::<Vec<_>>(),
        "players": per,
        "sessions": sessions,
        "heat": heat_v,
        "trail": trail_v,
        "recent": recent,
        "cost": cost,
        "probe": probe,
        "never": {
            "maps": cluster.iter().filter(|(m, _)| !visited_maps.contains(m)).map(|(_, t)| t.clone()).collect::<Vec<_>>(),
            "tamed": missing(&creatures, &tamed_any),
            "killed": missing(&creatures, &killed_any),
            "engrams": missing(&engrams, &learned_any),
            "crafted": missing(&items, &crafted_any).len(),
            "stats": stats.iter().filter(|s| !leveled_any.contains(**s)).collect::<Vec<_>>(),
            "creatures_total": creatures.len(),
            "engrams_total": engrams.len(),
            "items_total": items.len(),
        },
        "clients": clients(c, &dayv, now),
    })
}

/// One line per 10-second stretch of a client session, as the DLL posted them.
pub fn store_timeline(c: &Config, body: &[u8]) -> Result<String, &'static str> {
    if body.len() > 512 * 1024 {
        return Err("timeline chunk exceeds 512 KB");
    }
    let v: Value = serde_json::from_slice(body).map_err(|_| "invalid JSON")?;
    let sid = s(&v, "session_id");
    if sid.len() < 4 || sid.len() > 40 || !sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("invalid session_id");
    }
    let dir = client_sessions_dir(c);
    std::fs::create_dir_all(&dir).map_err(|_| "could not create dir")?;
    let head = json!({ "k": "head", "machine": s(&v, "machine"), "player": s(&v, "player"), "gpu": s(&v, "gpu"), "renderer": s(&v, "renderer") });
    let mut out = serde_json::to_string(&head).unwrap() + "\n";
    for key in ["buckets", "loads"] {
        for b in v.get(key).and_then(Value::as_array).into_iter().flatten() {
            let mut b = b.clone();
            if let (Some(x), Some(y), Some(o)) = (b.get("x").and_then(Value::as_f64), b.get("y").and_then(Value::as_f64), b.as_object().cloned()) {
                let (lat, lon) = latlon(s(&b, "map"), x, y);
                let mut o = o;
                o.insert("lat".into(), json!((lat * 10.0).round() / 10.0));
                o.insert("lon".into(), json!((lon * 10.0).round() / 10.0));
                b = Value::Object(o);
            }
            out += &serde_json::to_string(&b).unwrap();
            out.push('\n');
        }
    }
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{sid}.jsonl"))).map_err(|_| "open failed")?;
    f.write_all(out.as_bytes()).map_err(|_| "write failed")?;
    Ok(sid.to_string())
}

fn clients(c: &Config, dayv: &[String], now: u64) -> Value {
    let from = now.saturating_sub(dayv.len() as u64 * 86_400_000);
    let Ok(rd) = std::fs::read_dir(client_sessions_dir(c)) else { return json!([]) };
    let mut out = vec![];
    for e in rd.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let sid = e.path().file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let (mut head, mut buckets, mut loads) = (Value::Null, vec![], vec![]);
        for l in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
            match s(&v, "k") {
                "head" => head = v,
                "load" => loads.push(v),
                _ => buckets.push(v),
            }
        }
        let end = buckets.last().map_or(0, |b| n(b, "t") as u64);
        if end < from || buckets.is_empty() {
            continue;
        }
        buckets.sort_by_key(|b| n(b, "t") as u64);
        out.push(json!({ "id": sid, "machine": s(&head, "machine"), "player": s(&head, "player"), "gpu": s(&head, "gpu"), "renderer": s(&head, "renderer"),
            "start": n(&buckets[0], "t") as u64 - (n(&buckets[0], "s") * 1000.0) as u64, "end": end, "buckets": buckets, "loads": loads }));
    }
    out.sort_by_key(|v| std::cmp::Reverse(v["end"].as_u64().unwrap_or(0)));
    out.truncate(30);
    Value::Array(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn days_and_coords() {
        assert_eq!(super::utc_day(1_796_601_600_000), "2026-12-07");
        assert_eq!(super::day_names(2, 1_796_601_600_000), vec!["2026-12-06".to_string(), "2026-12-07".to_string()]);
        let (lat, lon) = super::latlon("TheIsland", 80000.0, -160000.0);
        assert_eq!((lat, lon), (30.0, 60.0));
    }
}
