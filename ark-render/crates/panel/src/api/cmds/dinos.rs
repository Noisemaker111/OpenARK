//! `dinos`: the wild dino census of one map (species, levels, aggression, spawn zones).
use crate::api::{Access, ApiError, Arg, Command, Ctx};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DinosArgs {
    map: String,
    #[serde(default)]
    cached: bool,
    #[serde(default)]
    all: bool,
}

pub struct Dinos;
impl Command for Dinos {
    type Args = DinosArgs;
    type Output = Value;
    const NAME: &'static str = "dinos";
    const SUMMARY: &'static str = "wild dino census of a map (species, levels, aggression, spawn zones)";
    const ARGS: &'static [Arg] = &[
        Arg::words("map", "map name"),
        Arg::flag("cached", "use the last census instead of a fresh scan"),
        Arg::flag("all", "list every species and active zone in the text output"),
    ];
    const ACCESS: Access = Access::Friend;
    async fn run(ctx: Ctx, a: DinosArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let m = super::map_of(&c, &a.map)?;
        let mut v = crate::dinos::read_census(&c, &m.map, !a.cached).await?;
        if let Some(o) = v.as_object_mut() {
            o.entry("title").or_insert_with(|| Value::from(m.title.clone()));
            if a.all {
                o.insert("show_all".into(), Value::Bool(true));
            }
        }
        Ok(v)
    }
    fn text(d: &Value) -> String {
        dinos_text(d)
    }
}

fn dinos_text(d: &Value) -> String {
    let show_all = d["show_all"] == true;
    let u = |k: &str| d[k].as_u64().unwrap_or(0);
    let total = u("total_wild");
    let mut out = format!(
        "{} — {total} wild dinos ({} species)  ·  scanned in {:.1} ms\n",
        d["title"].as_str().or(d["map"].as_str()).unwrap_or(""),
        u("species_count"),
        d["scan_ms"].as_f64().unwrap_or(0.0)
    );
    out.push_str(&format!(
        "  Levels:     avg {:.1}  (min {}, max {}, {} at 120+)\n",
        d["avg_level"].as_f64().unwrap_or(0.0),
        d["min_level"].as_i64().unwrap_or(0),
        d["max_level"].as_i64().unwrap_or(0),
        u("level_120_plus")
    ));
    out.push_str(&format!("  Aggressive: {:.1}% ({} of {total})\n", d["aggressive_pct"].as_f64().unwrap_or(0.0), u("aggressive_count")));
    let track_s = u("tracking_s");
    let win = if track_s < 60 { format!("{track_s}s tracked") } else { format!("{}m tracked", track_s / 60) };
    out.push_str(&format!(
        "  Zones:      {} active, {} below normal  ·  last 5m: +{} / -{}  ·  10m: +{} / -{} ({win})\n\n",
        u("zones_enabled"),
        u("zones_below_normal"),
        u("spawns_5m"),
        u("deaths_5m"),
        u("spawns_10m"),
        u("deaths_10m")
    ));
    let species = d["species"].as_array().cloned().unwrap_or_default();
    let limit = if show_all { species.len() } else { 30.min(species.len()) };
    out.push_str(&format!("  {:<26} {:>5}  {:>5}  {:>9}  {:>4}  {:>6}\n", "Species", "Count", "Avg", "Min-Max", "120+", "Aggro"));
    for s in species.iter().take(limit) {
        let range = format!("{}-{}", s["min_level"].as_i64().unwrap_or(0), s["max_level"].as_i64().unwrap_or(0));
        out.push_str(&format!(
            "  {:<26} {:>5}  {:>5.1}  {:>9}  {:>4}  {:>5.0}%\n",
            s["species"].as_str().unwrap_or(""),
            s["count"].as_u64().unwrap_or(0),
            s["avg_level"].as_f64().unwrap_or(0.0),
            range,
            s["level_120_plus"].as_u64().unwrap_or(0),
            s["aggressive_pct"].as_f64().unwrap_or(0.0)
        ));
    }
    if species.len() > limit {
        out.push_str(&format!("  … {} more species (pass --all to show all)\n", species.len() - limit));
    }
    let zones = d["zones"].as_array().cloned().unwrap_or_default();
    let recent = |z: &&Value| z["below_normal"] == true || z["spawns_5m"].as_u64().unwrap_or(0) > 0 || z["deaths_5m"].as_u64().unwrap_or(0) > 0;
    let notable: Vec<&Value> = zones.iter().filter(|z| z["enabled"] == true).filter(|z| show_all || recent(z)).take(if show_all { usize::MAX } else { 40 }).collect();
    out.push_str(&format!("\n  Spawn zones ({}):\n", if show_all { "all active" } else { "below normal or with recent spawns/deaths" }));
    if notable.is_empty() {
        out.push_str("    none below normal and no spawns/deaths recorded yet\n");
    } else {
        out.push_str(&format!("  {:<36} {:<20} {:>9}  {:>5}  {:>9}  {:>5}\n", "Zone", "Type", "Cur/Des", "Fill", "5m +/-", "Fails"));
        for z in notable {
            let cd = format!("{}/{}", z["current"].as_i64().unwrap_or(0), z["desired"].as_i64().unwrap_or(0));
            let sd = format!("+{}/-{}", z["spawns_5m"].as_u64().unwrap_or(0), z["deaths_5m"].as_u64().unwrap_or(0));
            let flag = if z["below_normal"] == true { " !" } else { "" };
            out.push_str(&format!(
                "  {:<36} {:<20} {:>9}  {:>4.0}%  {:>9}  {:>5}{flag}\n",
                z["name"].as_str().unwrap_or(""),
                z["container"].as_str().unwrap_or(""),
                cd,
                z["fill_pct"].as_f64().unwrap_or(0.0),
                sd,
                z["num_spawn_failures"].as_i64().unwrap_or(0)
            ));
        }
    }
    out.trim_end().to_string()
}
