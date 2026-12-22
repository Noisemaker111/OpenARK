//! The Spell Book as a real book: four page designs, the open book the game draws, and the
//! open / turn / cast motion. Design 1 ("living 3D") is the one the game uses.
//!
//! Everything is laid out on a 1600x1000 page (`PAGE_W` x `PAGE_H`) and scaled into the screen.

mod creature;
mod motion;
mod paint;
mod quill;
mod shell;
mod spreads;

pub use motion::draw_flow_frame;

use super::{BookModel, BookTab, DietRole, GlyphDirection, Locomotion, SpellEntry, showcase_five_entries};
use crate::color::Color;
use crate::draw_cmd::{DrawList, TextAlign, TextureRef};

pub const PAGE_W: f32 = 1600.0;
pub const PAGE_H: f32 = 1000.0;
/// Seconds of the drawn flow clip.
pub const FLOW_SECS: f32 = 11.5;
/// Wild points from which a stat is worth a gold star.
pub const GREAT_WILD_POINTS: u16 = 45;

/// What a page knows beyond the stored summary. Empty or zero means "not known": the page leaves
/// it out rather than guessing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageNotes {
    /// `health_cur` is the creature's real health, not just its maximum.
    pub health_known: bool,
    pub food_cur: f32,
    pub food_max: f32,
    pub oxygen_max: f32,
    /// The player's own group ("Boss Team", "Breeding Lines", "Farming").
    pub group: String,
    /// What it is good for ("Boss Fighter · Heavy Brawler").
    pub role: String,
    pub stored_ago_secs: u32,
    pub stored_at: String,
    /// The notable things in its pack.
    pub carrying: String,
    /// Seconds to a baby's next cuddle.
    pub cuddle_secs: u32,
    /// Name of its breeding partner, when paired.
    pub mate: String,
}

/// Which facts a page puts up front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageEmphasis {
    Baby,
    BreedingPair,
    Flyer,
    Fighter,
    Keeper,
}

/// One up-front fact: its name, its value and a short note under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub note: String,
    pub great: bool,
}

impl PageEmphasis {
    pub fn of(e: &SpellEntry) -> Self {
        let spec = e.glyph_spec();
        let fights = e.page.role.contains("Fighter") || e.page.role.contains("Brawler") || (e.page.role.is_empty() && spec.role == DietRole::ApexPredator);
        if e.is_baby {
            Self::Baby
        } else if !e.page.mate.is_empty() {
            Self::BreedingPair
        } else if spec.locomotion == Locomotion::Flyer {
            Self::Flyer
        } else if fights {
            Self::Fighter
        } else {
            Self::Keeper
        }
    }

    /// The three facts this kind of page leads with.
    pub fn lead_facts(self, e: &SpellEntry) -> [Fact; 3] {
        let fact = |label, value: String, note: String| Fact { label, value, note, great: false };
        let stat = |label, value: String, pts: (u16, u16)| Fact { label, value, note: points_note(pts), great: pts.0 >= GREAT_WILD_POINTS };
        let health = || stat("Health", thousands(e.health_max), e.stat_points[0]);
        let food = || fact("Food", if e.page.food_max > 0.0 { format!("{:.0}%", 100.0 * e.page.food_cur / e.page.food_max) } else { "—".into() }, if e.page.food_max > 0.0 { "full right now".into() } else { String::new() });
        let (saddle, armor) = saddle_parts(e.saddle_label.as_deref());
        let saddle_fact = || match &armor {
            Some(a) => fact("Saddle", format!("{a}"), "armor".into()),
            None => fact("Saddle", if saddle.is_empty() { "None".into() } else { "Worn".into() }, String::new()),
        };
        let imprint = || fact("Imprint", format!("{}%", e.imprint_pct), String::new());
        match self {
            Self::Fighter => [health(), stat("Melee", format!("{:.0}%", e.melee_pct), e.stat_points[5]), saddle_fact()],
            Self::Flyer => [stat("Stamina", thousands(e.stamina_max), e.stat_points[1]), stat("Weight", thousands(e.weight_max), e.stat_points[4]), food()],
            Self::Baby => [
                fact("Grown", format!("{:.0}%", e.baby_age * 100.0), "still a baby".into()),
                fact("Next cuddle", if e.page.cuddle_secs > 0 { duration(e.page.cuddle_secs) } else { "—".into() }, "keeps imprint rising".into()),
                imprint(),
            ],
            Self::BreedingPair => {
                let best = [("Health", 0), ("Stamina", 1), ("Weight", 4), ("Melee", 5)].into_iter().max_by_key(|&(_, i)| e.stat_points[i].0).unwrap_or(("Health", 0));
                [
                    fact("Can mate", if e.mating_ready_secs == 0 { "Now".into() } else { duration(e.mating_ready_secs) }, "time left".into()),
                    fact("Mate", e.page.mate.clone(), "paired".into()),
                    stat(best.0, format!("{}", e.stat_points[best.1].0), e.stat_points[best.1]),
                ]
            }
            Self::Keeper => [food(), health(), fact("Carrying", format!("{}", e.inventory_count), "items in its pack".into())],
        }
    }
}

fn points_note((wild, tamed): (u16, u16)) -> String {
    match (wild, tamed) {
        (0, 0) => String::new(),
        (w, 0) => format!("{w} wild points"),
        (w, t) => format!("{w} wild + {t} trained"),
    }
}

/// `38420.0` -> `38,420`.
pub fn thousands(v: f32) -> String {
    let digits = format!("{:.0}", v.max(0.0));
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn duration(secs: u32) -> String {
    match secs {
        0..=59 => format!("{secs} sec"),
        60..=3599 => format!("{} min", secs / 60),
        3600..=86_399 => {
            let h = secs / 3600;
            format!("{h} hour{}", if h == 1 { "" } else { "s" })
        }
        _ => {
            let d = secs / 86_400;
            format!("{d} day{}", if d == 1 { "" } else { "s" })
        }
    }
}

/// `"Ascendant Rex Saddle (124.0 Armor)"` -> `("Ascendant Rex Saddle", Some("124"))`.
pub fn saddle_parts(label: Option<&str>) -> (String, Option<String>) {
    let Some(label) = label else { return (String::new(), None) };
    match label.rsplit_once(" (") {
        Some((name, rest)) if rest.ends_with("Armor)") => {
            let n = rest.trim_end_matches("Armor)").trim();
            (name.to_string(), Some(n.strip_suffix(".0").unwrap_or(n).to_string()))
        }
        _ => (label.to_string(), None),
    }
}

/// Sample notes for the showcase dinos (preview only).
pub(super) fn sample_notes(spell_id: u64) -> PageNotes {
    let n = |group: &str, role: &str, ago: u32, at: &str, carrying: &str, food: (f32, f32)| PageNotes {
        health_known: true,
        food_cur: food.0,
        food_max: food.1,
        group: group.into(),
        role: role.into(),
        stored_ago_secs: ago,
        stored_at: at.into(),
        carrying: carrying.into(),
        ..PageNotes::default()
    };
    match spell_id {
        1001 => PageNotes { oxygen_max: 570.0, ..n("Boss Team", "Boss Fighter · Heavy Brawler", 7_200, "The Island — Redwoods", "Raw prime meat, artifacts, medical brews", (3_120.0, 4_800.0)) },
        1002 => n("Favorites", "Camp mascot · Egg layer", 86_400 * 3, "The Island — Herbivore Island", "Stimberries, one egg, a flak hat", (380.0, 450.0)),
        1003 => n("Boss Team", "Hauler · Scout", 5_400, "Ragnarok — Highlands", "Metal ore, spare saddle, narcotics", (1_900.0, 2_400.0)),
        1004 => n("Favorites", "Ocean hunter", 43_200, "The Island — South Shore", "Cooked fish, silica pearls", (2_100.0, 2_600.0)),
        1005 => n("Boss Team", "Apex Brawler", 14_400, "The Island — Volcano", "Raw prime meat", (8_200.0, 9_000.0)),
        1006 => PageNotes { oxygen_max: 570.0, ..n("Breeding Lines", "Breeder · Boss Fighter", 900, "The Island — Redwoods", "Raw meat, element shards", (4_700.0, 4_900.0)) },
        1007 => PageNotes { cuddle_secs: 1_500, ..n("Babies", "Climber in training", 600, "Aberration — Blue Zone", "Aggeravic mushrooms", (610.0, 1_400.0)) },
        _ => n("Farming", "Metal harvester", 172_800, "Aberration — Green Zone", "Metal ore, stone", (2_000.0, 3_100.0)),
    }
}

/// Where the creature portrait comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BookArt {
    /// The preview's hand-built models (Rex and Dodo only; others show their glyph).
    StandIn,
    /// The game's render-target capture of the stored creature.
    Capture(TextureRef),
    /// No portrait available: the page shows the dino's glyph.
    Glyph,
}

/// Index tabs of the design: a label and its dye.
const DESIGN_TABS: [(&str, Color); 6] = [
    ("All dinos", Color::hex(0x6B4A2C, 1.0)),
    ("Boss Team", Color::hex(0x8E1B12, 1.0)),
    ("Breeding Lines", Color::hex(0x6E3A7A, 1.0)),
    ("Farming", Color::hex(0x5E7030, 1.0)),
    ("Favorites", Color::hex(0xC9962F, 1.0)),
    ("Babies", Color::hex(0x2F6E82, 1.0)),
];

fn ribbon_slots(entries: &[SpellEntry]) -> Vec<(u8, String, Color)> {
    let dyes = [0x8E2318, 0x6E5A22, 0x2C5A70, 0x1F5E52, 0x55264A];
    let mut slots: Vec<(u8, String, Color)> = entries
        .iter()
        .filter_map(|e| {
            let n = e.hotbar_slot?;
            (1..=5).contains(&n).then(|| (n, e.display_title().chars().take(12).collect(), Color::hex(dyes[usize::from(n - 1)], 1.0)))
        })
        .collect();
    slots.sort_by_key(|s| s.0);
    slots
}

/// Everything around the two pages' own writing.
struct Frame<'a> {
    entries: &'a [SpellEntry],
    tabs: &'a [(&'a str, Color)],
    active_tab: usize,
    search: &'a str,
    stored: usize,
    capacity: usize,
    find_keys: &'a str,
    hints: &'a [shell::Hint<'a>],
    page_no: usize,
    active_slot: Option<u8>,
}

/// Cover, tabs, slip and hints (under the pages).
fn book_under(list: &mut DrawList, f: &Frame) {
    shell::cover(list);
    shell::tabs(list, f.tabs, f.active_tab);
    shell::find_slip(list, f.search, f.stored, f.capacity, f.find_keys);
}

/// Ribbons, bookmark, dog-ears and hints (over the pages; each spread stitches its own gutter).
fn book_over(list: &mut DrawList, f: &Frame) {
    shell::ribbons(list, &ribbon_slots(f.entries), f.active_slot);
    shell::bookmark(list);
    shell::dog_ears(list, f.page_no, f.page_no + 1);
    shell::hint_bar(list, f.hints, 976.0);
}

/// Renders page design `n` (1..=4) full screen with the showcase Cinderjaw.
pub fn draw_design(list: &mut DrawList, n: u8) {
    let entries = showcase_five_entries();
    shell::backdrop(list);
    let frame = Frame {
        entries: &entries,
        tabs: &DESIGN_TABS,
        active_tab: 1,
        search: "",
        stored: 248,
        capacity: 500,
        find_keys: "/  or  Y",
        hints: &shell::DESIGN_HINTS,
        page_no: 37,
        active_slot: Some(1),
    };
    let ctx = spreads::Ctx::new(&entries[0], BookArt::StandIn, 1.4, 30.0);
    book_under(list, &frame);
    match n {
        1 => spreads::living(list, &ctx),
        2 => spreads::naturalist(list, &ctx),
        3 => spreads::awaken(list, &ctx),
        _ => spreads::compare(list, &ctx, &entries[5]),
    }
    book_over(list, &frame);
}

/// Fits the 1600x1000 book into `(x, y, w, h)`.
fn fit(x: f32, y: f32, w: f32, h: f32) -> (f32, [f32; 2]) {
    let s = (w / PAGE_W).min(h / PAGE_H);
    (s, [x + (w - PAGE_W * s) * 0.5, y + (h - PAGE_H * s) * 0.5])
}

/// The open book for the live model, as the game draws it inside `(x, y, w, h)`.
pub fn draw_open_book(list: &mut DrawList, m: &BookModel, art: BookArt, x: f32, y: f32, w: f32, h: f32) {
    let filtered = m.filtered_indices();
    let selected = m.selected.min(filtered.len().saturating_sub(1));
    let entry_at = |i: usize| filtered.get(i).and_then(|&i| m.entries.get(i));
    let tabs: Vec<(&str, Color)> = BookTab::ALL.iter().zip(DESIGN_TABS).map(|(t, (_, dye))| (t.label(), dye)).collect();
    let hints = [
        shell::Hint { keys: "← →", pad: "", what: "Turn page" },
        shell::Hint { keys: "Type", pad: "", what: "Search" },
        shell::Hint { keys: "Enter", pad: "", what: "Cast" },
        shell::Hint { keys: "Tab", pad: "", what: "Next chapter" },
        shell::Hint { keys: "Esc", pad: "", what: "Close" },
    ];
    let frame = Frame {
        entries: &m.entries,
        tabs: &tabs,
        active_tab: BookTab::ALL.iter().position(|&t| t == m.tab).unwrap_or(0),
        search: &m.search,
        stored: m.total_stored,
        capacity: m.max_capacity,
        find_keys: "just type",
        hints: &hints,
        page_no: selected * 2 + 1,
        active_slot: entry_at(selected).and_then(|e| e.hotbar_slot),
    };
    let mut book = DrawList::new(PAGE_W, PAGE_H);
    book_under(&mut book, &frame);
    let ctx = |e| spreads::Ctx { cooldown_secs: m.cooldown_secs, ..spreads::Ctx::new(e, art, m.anim_time_s, 30.0) };
    match entry_at(selected) {
        None => spreads::empty(&mut book, &m.search),
        Some(e) => {
            // Positive: the leaf sweeps forward from the previous page; negative: back from the next.
            let turn = m.page_turn_t;
            let other = if turn > 0.0 { selected.checked_sub(1).and_then(entry_at) } else { entry_at(selected + 1) };
            match other {
                Some(o) if turn.abs() > 0.001 && turn.abs() < 0.999 => {
                    let (from, to, t) = if turn > 0.0 { (o, e, turn) } else { (e, o, 1.0 + turn) };
                    motion::turning_spread(&mut book, &ctx(from), &ctx(to), t);
                }
                _ => spreads::living(&mut book, &ctx(e)),
            }
        }
    }
    if !m.search.is_empty() {
        spreads::index_overlay(&mut book, &m.entries, &filtered, selected, &m.search);
    }
    book_over(&mut book, &frame);
    if !m.status_hint.is_empty() {
        paint::lit(&mut book, shell::SPINE, 938.0, &m.status_hint, 18.0, paint::GOLD_LIGHT, TextAlign::Center);
    }
    let (s, d) = fit(x, y, w, h);
    paint::place(list, &book, s, d);
}

/// True when `dir` is drawn as the real book.
pub fn is_real_book(dir: GlyphDirection) -> bool {
    dir == GlyphDirection::RunicGrimoire
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    fn texts(list: &DrawList) -> Vec<&str> {
        list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect()
    }

    fn model() -> BookModel {
        BookModel {
            book_name: "Spell Book".into(),
            direction: GlyphDirection::RunicGrimoire,
            search: String::new(),
            tab: BookTab::All,
            entries: showcase_five_entries(),
            selected: 0,
            scroll_offset: 0,
            total_stored: 248,
            max_capacity: 500,
            cooldown_secs: 0,
            status_hint: String::new(),
            anim_time_s: 1.0,
            page_turn_t: 0.0,
        }
    }

    #[test]
    fn page_designs_lead_with_what_that_dino_needs() {
        let all = showcase_five_entries();
        let pick = |id| all.iter().find(|e| e.spell_id == id).expect("showcase dino");
        let labels = |e: &SpellEntry| PageEmphasis::of(e).lead_facts(e).map(|f| f.label);
        assert_eq!(PageEmphasis::of(pick(1001)), PageEmphasis::Fighter);
        assert_eq!(labels(pick(1001)), ["Health", "Melee", "Saddle"]);
        assert_eq!(PageEmphasis::of(pick(1003)), PageEmphasis::Flyer);
        assert_eq!(labels(pick(1003)), ["Stamina", "Weight", "Food"]);
        assert_eq!(PageEmphasis::of(pick(1007)), PageEmphasis::Baby);
        assert_eq!(labels(pick(1007)), ["Grown", "Next cuddle", "Imprint"]);
        let mut paired = pick(1006).clone();
        paired.page.mate = "Cinderjaw".into();
        assert_eq!(PageEmphasis::of(&paired), PageEmphasis::BreedingPair);
        assert_eq!(labels(&paired)[..2], ["Can mate", "Mate"]);
        let great = PageEmphasis::Fighter.lead_facts(pick(1001)).map(|f| f.great);
        assert_eq!(great, [true, true, false]);
    }

    #[test]
    fn page_designs_say_full_words_never_abbreviations() {
        for n in 1..=4 {
            let mut list = DrawList::new(PAGE_W, PAGE_H);
            draw_design(&mut list, n);
            let all = texts(&list);
            assert!(all.len() > 20, "design {n} has writing");
            for text in all {
                for word in text.split(|c: char| !c.is_ascii_alphabetic()) {
                    assert!(!["WGHT", "STAM", "IMP", "FAV", "HP", "Lv"].contains(&word), "design {n}: {text:?}");
                }
            }
        }
    }

    #[test]
    fn page_designs_never_guess_what_the_server_has_not_sent() {
        let mut m = model();
        m.entries.truncate(1);
        m.entries[0].page = PageNotes::default();
        m.entries[0].saddle_label = None;
        m.entries[0].stat_points = [(0, 0); 6];
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_open_book(&mut list, &m, BookArt::Glyph, 0.0, 0.0, 1920.0, 1080.0);
        let all = texts(&list).join("\n");
        for claim in ["Unhurt", "hungry", "Stored 0", "wild points"] {
            assert!(!all.contains(claim), "claims {claim:?} with no data");
        }
    }

    #[test]
    fn page_designs_open_book_fits_any_screen_and_turns_both_ways() {
        let mut m = model();
        for (w, h) in [(1280.0, 720.0), (1920.0, 1080.0), (3840.0, 2160.0)] {
            for (selected, turn) in [(0, 0.0), (1, 0.5), (0, -0.5)] {
                (m.selected, m.page_turn_t) = (selected, turn);
                let mut list = DrawList::new(w, h);
                draw_open_book(&mut list, &m, BookArt::StandIn, 0.0, 0.0, w, h);
                for cmd in &list.cmds {
                    if let DrawCmd::Triangle { tris, .. } = cmd {
                        assert!(tris.iter().flatten().all(|v| v.x.is_finite() && v.y.is_finite() && v.x > -w * 0.05 && v.x < w * 1.05 && v.y > -h * 0.1 && v.y < h * 1.1));
                    }
                }
                assert!(!list.cmds.is_empty());
            }
        }
    }

    #[test]
    fn page_designs_format_numbers_times_and_saddles() {
        assert_eq!(thousands(38_420.0), "38,420");
        assert_eq!(thousands(980.0), "980");
        assert_eq!(duration(7_200), "2 hours");
        assert_eq!(saddle_parts(Some("Ascendant Rex Saddle (124.0 Armor)")), ("Ascendant Rex Saddle".into(), Some("124".into())));
        assert_eq!(saddle_parts(Some("Flak Captain Hat Skin")), ("Flak Captain Hat Skin".into(), None));
    }
}
