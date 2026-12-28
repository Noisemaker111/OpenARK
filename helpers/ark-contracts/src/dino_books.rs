//! What each Dino Book shows about a dino. The server writes the lines for the viewer's own book, so
//! what that book does not show is never sent to its player. Which book shows what is data:
//! `dino_books.tsv`.

/// One thing a book can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    /// Health and food in words.
    Condition,
    Temper,
    /// About which food.
    FoodHint,
    /// Roughly how long a tame takes.
    TameRough,
    /// Whether the tame will want narcotics.
    Narcotics,
    KnockoutRough,
    Breeding,
    /// The real numbers.
    Stats,
    /// Food count, time and effectiveness.
    TameExact,
    /// Arrows from a 100% crossbow.
    Crossbow,
    /// The highest each stat can be.
    StatMax,
    /// Arrows from the viewer's own weapon.
    OwnWeapon,
}

const TABLE: &str = include_str!("dino_books.tsv");

impl Feature {
    pub const ALL: [Self; 12] = [
        Self::Condition,
        Self::Temper,
        Self::FoodHint,
        Self::TameRough,
        Self::Narcotics,
        Self::KnockoutRough,
        Self::Breeding,
        Self::Stats,
        Self::TameExact,
        Self::Crossbow,
        Self::StatMax,
        Self::OwnWeapon,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Condition => "condition",
            Self::Temper => "temper",
            Self::FoodHint => "food_hint",
            Self::TameRough => "tame_rough",
            Self::Narcotics => "narcotics",
            Self::KnockoutRough => "knockout_rough",
            Self::Breeding => "breeding",
            Self::Stats => "stats",
            Self::TameExact => "tame_exact",
            Self::Crossbow => "crossbow",
            Self::StatMax => "stat_max",
            Self::OwnWeapon => "own_weapon",
        }
    }

    /// The first book that shows it: 1 metal, 2 fabricator, 3 Tek.
    pub fn first_book(self) -> u8 {
        let row = TABLE.lines().filter_map(|l| l.split_once('\t')).find(|(name, _)| *name == self.name());
        // A feature missing from the table is shown by no book.
        row.and_then(|(_, tier)| tier.trim().parse().ok()).unwrap_or(u8::MAX)
    }

    pub fn in_book(self, tier: u8) -> bool {
        tier >= self.first_book()
    }
}

/// The share of the full discovery time book `tier` takes, from the table's `discover_time` row.
pub fn discover_time(tier: u8) -> f32 {
    let row = TABLE.lines().filter_map(|l| l.split_once('\t')).find(|(name, _)| *name == "discover_time");
    row.and_then(|(_, times)| times.split('\t').nth(usize::from(tier.clamp(1, 3) - 1))?.trim().parse().ok()).unwrap_or(1.0)
}

/// One line of a page or a ping card.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub label: String,
    pub value: String,
    /// `(now, max)` for a line a page may draw as one of ARK's bars.
    pub gauge: Option<(f32, f32)>,
}

/// Lines on the wire: `label=value[=now,max]` joined by `~`, none of which a field may hold.
pub fn encode_lines(lines: &[Line]) -> String {
    let clean = |t: &str| t.chars().filter(|c| !matches!(c, '|' | ';' | '~' | '=') && !c.is_control()).take(48).collect::<String>();
    lines
        .iter()
        .map(|l| {
            let gauge = l.gauge.map_or_else(String::new, |(now, max)| format!("={now:.0},{max:.0}"));
            format!("{}={}{gauge}", clean(&l.label), clean(&l.value))
        })
        .collect::<Vec<_>>()
        .join("~")
}

pub fn decode_lines(text: &str) -> Vec<Line> {
    text.split('~')
        .filter_map(|part| {
            let mut p = part.split('=');
            let (label, value) = (p.next()?, p.next()?);
            let gauge = p.next().and_then(|g| g.split_once(',')).and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
            Some(Line { label: label.into(), value: value.into(), gauge })
        })
        .collect()
}

/// What the server knows about a dino. `None` where ARK has no such thing for this one, such as a
/// knockout for a tame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub wild: bool,
    pub temper: String,
    /// `(now, max)`.
    pub health: (f32, f32),
    pub stamina: (f32, f32),
    pub food: (f32, f32),
    pub torpor: (f32, f32),
    pub oxygen: f32,
    pub weight: f32,
    pub melee_pct: f32,
    pub speed_pct: f32,
    pub imprint_pct: f32,
    pub taming: Option<Taming>,
    pub knockout: Option<Knockout>,
    /// `"Lays eggs"` or `"Gives birth"`.
    pub breeding: Option<String>,
    /// The highest health, stamina, weight and melee this level of creature can reach.
    pub stat_max: Option<[f32; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Taming {
    /// The food it tames fastest on.
    pub food: String,
    pub bites: u32,
    pub seconds: f32,
    /// 0..1.
    pub effectiveness: f32,
    pub narcotics: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knockout {
    /// Tranq arrows from a crossbow at 100% damage.
    pub crossbow: u32,
    /// The same from the viewer's best tranq weapon, when they have one.
    pub own: Option<u32>,
}

fn minutes(seconds: f32) -> String {
    let s = seconds.max(0.0).round() as u32;
    if s >= 3600 { format!("{} h {} min", s / 3600, s % 3600 / 60) } else { format!("{} min {} s", s / 60, s % 60) }
}

fn level_of_health((now, max): (f32, f32)) -> &'static str {
    match now / max.max(1.0) {
        r if r > 0.95 => "Unhurt",
        r if r > 0.5 => "Hurt",
        _ => "Badly hurt",
    }
}

/// The lines book `tier` shows about a dino, never one a later book adds.
pub fn lines(tier: u8, f: &Facts) -> Vec<Line> {
    let mut out = Vec::new();
    let has = |feature: Feature| feature.in_book(tier);
    let mut gauges = Vec::new();
    let mut add = |label: &str, value: String| out.push(Line { label: label.into(), value, gauge: None });
    if has(Feature::Temper) && !f.temper.is_empty() {
        add("Temper", f.temper.clone());
    }
    // Every stat is a bar. The Tek book's run to the highest the creature can reach.
    let most = f.stat_max.filter(|_| has(Feature::StatMax));
    if has(Feature::Stats) {
        let held = [("Health", f.health, most.map(|m| m[0])), ("Stamina", f.stamina, most.map(|m| m[1])), ("Food", f.food, None), ("Torpor", f.torpor, None)];
        for (label, (now, max), most) in held {
            if max > 0.0 {
                let top = most.map_or_else(String::new, |m| format!("  (most {m:.0})"));
                gauges.push(Line { label: label.into(), value: format!("{:.0} / {max:.0}{top}", now.max(0.0)), gauge: Some((now.max(0.0), max)) });
            }
        }
        let rated = [
            ("Weight", f.weight, "", most.map(|m| m[2])),
            ("Oxygen", f.oxygen, "", None),
            ("Melee", f.melee_pct, " %", most.map(|m| m[3])),
            ("Speed", f.speed_pct, " %", None),
            ("Imprint", f.imprint_pct, " %", None),
        ];
        for (label, v, unit, most) in rated {
            if v > 0.0 {
                let top = most.filter(|&m| m >= v);
                let value = top.map_or_else(|| format!("{v:.0}{unit}"), |m| format!("{v:.0} / {m:.0}{unit}"));
                gauges.push(Line { label: label.into(), value, gauge: Some((v, top.unwrap_or(v))) });
            }
        }
    } else if has(Feature::Condition) {
        // Thirds only: the first book tells how it looks, never a number.
        let thirds = |(now, max): (f32, f32)| Some(((now / max * 3.0).ceil().clamp(1.0, 3.0), 3.0));
        if f.health.1 > 0.0 {
            gauges.push(Line { label: "Health".into(), value: level_of_health(f.health).into(), gauge: thirds(f.health) });
        }
        if f.food.1 > 0.0 {
            let fed = if f.food.0 / f.food.1 > 0.6 { "Fed" } else { "Hungry" };
            gauges.push(Line { label: "Food".into(), value: fed.into(), gauge: thirds(f.food) });
        }
    }
    if let Some(t) = &f.taming {
        // The exact count names the food itself.
        if has(Feature::FoodHint) && !has(Feature::TameExact) {
            add("Eats", t.food.clone());
        }
        if has(Feature::TameExact) {
            add("Taming", format!("{} x {}", t.bites, t.food));
            add("Tame time", minutes(t.seconds));
            add("Effectiveness", format!("{:.0} %", t.effectiveness * 100.0));
            add("Narcotics", t.narcotics.to_string());
        } else {
            if has(Feature::TameRough) {
                let rough = match t.seconds {
                    s if s < 600.0 => "A quick tame",
                    s if s < 3600.0 => "A long tame",
                    _ => "A very long tame",
                };
                add("Taming", rough.into());
            }
            if has(Feature::Narcotics) && t.narcotics > 0 {
                add("Narcotics", "Might need them".into());
            }
        }
    }
    if let Some(k) = f.knockout {
        if has(Feature::Crossbow) {
            add("Crossbow arrows", k.crossbow.to_string());
        } else if has(Feature::KnockoutRough) {
            let rough = match k.crossbow {
                0..=5 => "Goes down easily",
                6..=20 => "Takes a few volleys",
                _ => "Very hard to put down",
            };
            add("Knockout", rough.into());
        }
        if has(Feature::OwnWeapon)
            && let Some(own) = k.own
        {
            add("Your weapon", format!("{own} shots"));
        }
    }
    if has(Feature::Breeding)
        && let Some(b) = &f.breeding
    {
        add("Breeding", b.clone());
    }
    // The bars head the page.
    gauges.append(&mut out);
    gauges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            wild: true,
            temper: "Aggressive".into(),
            health: (900.0, 1100.0),
            stamina: (400.0, 400.0),
            food: (2000.0, 3000.0),
            torpor: (0.0, 1550.0),
            weight: 500.0,
            melee_pct: 210.0,
            taming: Some(Taming { food: "Prime Meat".into(), bites: 31, seconds: 2400.0, effectiveness: 0.92, narcotics: 12 }),
            knockout: Some(Knockout { crossbow: 26, own: Some(11) }),
            breeding: Some("Lays eggs".into()),
            stat_max: Some([9000.0, 2000.0, 1500.0, 700.0]),
            ..Facts::default()
        }
    }

    fn text(tier: u8) -> String {
        lines(tier, &facts()).iter().map(|l| format!("{}: {}\n", l.label, l.value)).collect()
    }

    #[test]
    fn each_better_book_discovers_faster() {
        assert!(discover_time(1) > discover_time(2) && discover_time(2) > discover_time(3) && discover_time(3) > 0.0);
    }

    #[test]
    fn lines_survive_the_wire() {
        let said = lines(3, &facts());
        assert!(said[0].gauge.is_some());
        assert_eq!(decode_lines(&encode_lines(&said)), said);
    }

    #[test]
    fn every_feature_is_in_the_table() {
        for f in Feature::ALL {
            assert!((1..=3).contains(&f.first_book()), "{f:?}");
        }
    }

    #[test]
    fn a_book_never_tells_what_a_later_book_adds() {
        let (first, second, tek) = (text(1), text(2), text(3));
        for hidden in ["900", "500", "31", "26", "11", "9000", "92", "12"] {
            assert!(!first.contains(hidden), "{hidden}: {first}");
        }
        for said in ["Temper: Aggressive", "Health: Hurt", "Food: Fed", "Eats: Prime Meat", "Taming: A long tame", "Might need them", "Very hard to put down", "Lays eggs"] {
            assert!(first.contains(said), "{said}: {first}");
        }
        for said in ["Health: 900 / 1100", "Weight: 500", "Taming: 31 x Prime Meat", "Crossbow arrows: 26", "Narcotics: 12"] {
            assert!(second.contains(said), "{said}: {second}");
        }
        assert!(!second.contains("Your weapon") && !second.contains("9000"));
        assert!(tek.contains("Your weapon: 11 shots") && tek.contains("Health: 900 / 1100  (most 9000)") && tek.contains("Weight: 500 / 1500"));
    }
}
