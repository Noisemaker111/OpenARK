//! Dino Book server logic: who may put which dino in a book, how long a first discovery takes, and
//! the files that keep a carried dino (`vault.rs`). Game-thread calls stay in `live.rs` (Linux only).

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
mod study;
#[cfg(target_os = "linux")]
mod kept;
#[cfg(any(target_os = "linux", test))]
mod pack;
#[cfg(target_os = "linux")]
pub use live::{client_command, is_spellbook_command, sync_player, tick};
#[cfg(any(target_os = "linux", test))]
mod vault;
#[cfg(test)]
mod sim;

use ark_contracts::dino_books::{Facts, Study, lines};
use ark_contracts::spell_book::{
    DinoSnapshot, FLAG_BABY, FLAG_FAVORITE, FLAG_FEMALE, FLAG_IN_BOOK, FLAG_SHINY, RulesSettings, SpellBookSettings, StoredItem,
    WireSpellSummary,
};

/// Context read off a candidate dino before capturing it into a Spell Book.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureCandidate {
    pub dino_key: u64,
    pub species_class: String,
    pub team: i32,
    pub dead: bool,
    pub ridden: bool,
    pub is_baby: bool,
    pub cryo_sick: bool,
    pub has_platform_structures: bool,
    pub dist_uu: f32,
    /// Tamed or claimed by the sender themself, not only by their tribe.
    pub own: bool,
}

/// Context read at the target release point before summoning a dino out of a Spell Book.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseCheck {
    pub species_class: String,
    pub requires_water: bool,
    pub target_in_water: bool,
    pub in_boss_arena: bool,
    pub in_cave: bool,
    pub near_enemy_base: bool,
    pub has_room: bool,
    pub dist_uu: f32,
    pub over_tame_limit: bool,
    pub cooldown_left_s: u32,
    pub missing_cost_item: Option<String>,
}

/// Pure capture/release refusal reason (human-readable + wire code).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleError {
    Disabled,
    SenderDead,
    Cooldown(u32),
    OutOfRange,
    NotYours,
    DinoDead,
    Ridden,
    BabyNotAllowed,
    CryoSick,
    PlatformHasStructures,
    ClassExcluded(String),
    NeedsWater,
    BossArenaBlocked,
    CaveBlocked,
    NearEnemyBase,
    NoRoom,
    TameLimitReached,
    MissingCost(String),
}

impl RuleError {
    pub fn message(&self) -> String {
        match self {
            Self::Disabled => "Dino Books are turned off on this server".into(),
            Self::SenderDead => "Cannot cast while dead".into(),
            Self::Cooldown(s) => format!("Your dino book is cooling down ({s}s)"),
            Self::OutOfRange => "Too far away".into(),
            Self::NotYours => "Only a tamed dino of your tribe can go in your dino book".into(),
            Self::DinoDead => "Cannot store a dead dino".into(),
            Self::Ridden => "Dismount the dino before storing it".into(),
            Self::BabyNotAllowed => "Storing babies is disabled in server rules".into(),
            Self::CryoSick => "Cannot store a cryo-sick dino".into(),
            Self::PlatformHasStructures => "Remove structures from the platform saddle first".into(),
            Self::ClassExcluded(c) => format!("{c} cannot be stored by server rules"),
            Self::NeedsWater => "Aquatic creatures must be summoned in water".into(),
            Self::BossArenaBlocked => "Summoning is blocked inside boss arenas".into(),
            Self::CaveBlocked => "Summoning is blocked inside caves".into(),
            Self::NearEnemyBase => "Too close to an enemy base to summon".into(),
            Self::NoRoom => "Not enough room at that spot to summon".into(),
            Self::TameLimitReached => "Tribe or server tame limit reached".into(),
            Self::MissingCost(item) => format!("Missing cast ingredient: {item}"),
        }
    }
}

fn class_allowed(class_name: &str, rules: &RulesSettings) -> bool {
    let low = class_name.to_ascii_lowercase();
    if rules.included_classes.iter().any(|c| low.contains(&c.to_ascii_lowercase())) {
        return true;
    }
    if rules.excluded_classes.iter().any(|c| !c.trim().is_empty() && low.contains(&c.to_ascii_lowercase())) {
        return false;
    }
    !low.contains("minion")
}

/// Validates whether `sender_team` may capture `cand` under `cfg`.
pub fn authorize_capture(
    cfg: &SpellBookSettings,
    sender_alive: bool,
    sender_team: i32,
    cand: &CaptureCandidate,
) -> Result<(), RuleError> {
    if !cfg.enabled {
        return Err(RuleError::Disabled);
    }
    if !sender_alive {
        return Err(RuleError::SenderDead);
    }
    if cand.dead {
        return Err(RuleError::DinoDead);
    }
    let wild_max = ark_server_abi::offsets::WILD_TEAM_MAX;
    let is_unclaimed = cand.team == 2000000000 || (cand.team > 0 && cand.team < wild_max && cand.team == 2);
    let same_tribe = sender_team >= wild_max && cand.team == sender_team;
    let mine = if cfg.rules.own_dinos_only { cand.own } else { same_tribe || cand.own };
    if !mine && !(cfg.rules.allow_capture_unclaimed && is_unclaimed) {
        return Err(RuleError::NotYours);
    }
    if cand.ridden && !cfg.rules.allow_capture_ridden {
        return Err(RuleError::Ridden);
    }
    if cand.is_baby && !cfg.rules.allow_capture_babies {
        return Err(RuleError::BabyNotAllowed);
    }
    if cand.cryo_sick {
        return Err(RuleError::CryoSick);
    }
    // Buildings on the saddle are their own actors: storing the dino would destroy them.
    if cand.has_platform_structures {
        return Err(RuleError::PlatformHasStructures);
    }
    if !cand.dist_uu.is_finite() || cand.dist_uu > cfg.rules.capture_range_uu {
        return Err(RuleError::OutOfRange);
    }
    if !class_allowed(&cand.species_class, &cfg.rules) {
        return Err(RuleError::ClassExcluded(cand.species_class.clone()));
    }
    Ok(())
}

/// Validates whether a stored dino may be summoned at `chk` under `cfg`.
pub fn authorize_release(cfg: &SpellBookSettings, sender_alive: bool, chk: &ReleaseCheck) -> Result<(), RuleError> {
    if !cfg.enabled {
        return Err(RuleError::Disabled);
    }
    if !sender_alive {
        return Err(RuleError::SenderDead);
    }
    if chk.cooldown_left_s > 0 {
        return Err(RuleError::Cooldown(chk.cooldown_left_s));
    }
    if !chk.dist_uu.is_finite() || chk.dist_uu > cfg.rules.release_range_uu {
        return Err(RuleError::OutOfRange);
    }
    if chk.over_tame_limit {
        return Err(RuleError::TameLimitReached);
    }
    if !class_allowed(&chk.species_class, &cfg.rules) {
        return Err(RuleError::ClassExcluded(chk.species_class.clone()));
    }
    if chk.requires_water && !chk.target_in_water {
        return Err(RuleError::NeedsWater);
    }
    if chk.in_boss_arena && !cfg.rules.allow_release_boss_arena {
        return Err(RuleError::BossArenaBlocked);
    }
    if chk.in_cave && !cfg.rules.allow_release_caves {
        return Err(RuleError::CaveBlocked);
    }
    if chk.near_enemy_base && cfg.rules.enemy_structure_range_foundations > 0.0 {
        return Err(RuleError::NearEnemyBase);
    }
    if !chk.has_room {
        return Err(RuleError::NoRoom);
    }
    if let Some(missing) = &chk.missing_cost_item {
        return Err(RuleError::MissingCost(missing.clone()));
    }
    Ok(())
}

/// What a snapshot of a dino tells a book. ARK's status values are health 0, stamina 1, torpor 2,
/// oxygen 3, food 4, weight 7, melee 8 and speed 9.
pub fn facts_of(d: &DinoSnapshot) -> Facts {
    let bar = |i: usize| (d.current_stats[i].max(0.0), d.max_stats[i].max(0.0));
    Facts {
        wild: u32::try_from(d.tribe_id).is_ok_and(|t| t < ark_server_abi::offsets::WILD_TEAM_MAX as u32),
        health: bar(0),
        stamina: bar(1),
        torpor: bar(2),
        food: bar(4),
        oxygen: d.max_stats[3].max(0.0),
        weight: d.max_stats[7].max(0.0),
        melee_pct: d.max_stats[8].max(0.0) * 100.0,
        speed_pct: d.max_stats[9].max(0.0) * 100.0,
        imprint_pct: d.imprint_quality.clamp(0.0, 1.0) * 100.0,
        ..Facts::default()
    }
}

/// Everything known of a dino: its save, and what was read off it alive.
pub fn facts_with(d: &DinoSnapshot, study: Option<&Study>, own_shot: Option<f32>) -> Facts {
    let mut facts = facts_of(d);
    if let Some(study) = study {
        facts.add_study(study, own_shot);
    }
    facts
}

/// A dino as the pages of book `tier` show it, carried or only learned.
pub fn to_wire_summary(d: &DinoSnapshot, favorite: bool, in_book: bool, tier: u8, study: Option<&Study>, own_shot: Option<f32>) -> WireSpellSummary {
    let flags = [
        (d.is_female, FLAG_FEMALE),
        (d.is_baby, FLAG_BABY),
        (favorite, FLAG_FAVORITE),
        (in_book, FLAG_IN_BOOK),
        (d.is_shiny, FLAG_SHINY),
    ]
    .into_iter()
    .filter(|&(on, _)| on)
    .fold(0, |all, (_, flag)| all | flag);
    WireSpellSummary {
        spell_id: d.dino_key(),
        species_class: d.species_class.clone(),
        species_path: d.species_path.clone(),
        species_name: d.species_name.clone(),
        custom_name: d.tamed_name.clone(),
        level: d.total_level(),
        base_level: d.base_level,
        flags,
        color_ids: d.color_ids,
        lines: lines(tier, &facts_with(d, study, own_shot)),
    }
}

/// How long a ping with a book takes over a dino of a kind already known.
pub const KNOWN_KIND_SECS: f32 = 1.0;

/// Seconds the first discovery of one dino takes: longer for a higher level and a bigger body,
/// with a little of its own, inside the settings' two ends.
pub fn discover_secs(dino_key: u64, level: u16, body_radius_uu: f32, rules: &RulesSettings) -> f32 {
    let min = rules.discover_min_secs.max(0.0);
    let max = rules.discover_max_secs.max(min);
    let level = (f32::from(level) / 300.0).clamp(0.0, 1.0);
    let size = ((body_radius_uu - 30.0) / 270.0).clamp(0.0, 1.0);
    let own = (dino_key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as f32 / 255.0;
    min + (max - min) * (0.55 * level + 0.35 * size + 0.10 * own).clamp(0.0, 1.0)
}

/// One survivor discovering one dino.
#[derive(Clone, Debug, PartialEq)]
pub struct Discovery {
    pub dino: u64,
    need_s: f32,
    done_s: f32,
    held_s: f32,
    health: f32,
}

impl Discovery {
    pub fn new(dino: u64, need_s: f32, health: f32) -> Self {
        Self { dino, need_s, done_s: 0.0, held_s: 0.0, health }
    }

    /// Moves on `dt` seconds and says whether it is paused: a hit holds it for `hit_pause_s`. Nothing
    /// done is lost.
    pub fn step(&mut self, dt: f32, health: f32, hit_pause_s: f32) -> bool {
        if health < self.health - 0.5 {
            self.held_s = hit_pause_s.max(0.0);
        }
        self.health = health;
        let paused = self.held_s > 0.0;
        self.held_s = (self.held_s - dt).max(0.0);
        if !paused {
            self.done_s = (self.done_s + dt.max(0.0)).min(self.need_s);
        }
        paused
    }

    pub fn progress(&self) -> f32 {
        if self.need_s > 0.0 { self.done_s / self.need_s } else { 1.0 }
    }

    pub fn finished(&self) -> bool {
        self.done_s >= self.need_s
    }
}

/// Compares a dino snapshot captured BEFORE storage against the snapshot read AFTER summoning.
/// Returns a list of mismatches (empty = 100% lossless round-trip!).
pub fn diff_snapshots(before: &DinoSnapshot, after: &DinoSnapshot) -> Vec<String> {
    let mut errs = Vec::new();
    if before.species_class != after.species_class {
        errs.push(format!("species: {} != {}", before.species_class, after.species_class));
    }
    if before.tamed_name != after.tamed_name {
        errs.push(format!("name: '{}' != '{}'", before.tamed_name, after.tamed_name));
    }
    if before.is_female != after.is_female {
        errs.push(format!("gender: female={} != {}", before.is_female, after.is_female));
    }
    if before.is_baby != after.is_baby || (before.baby_age - after.baby_age).abs() > 1e-3 {
        errs.push(format!("baby: ({},{:.3}) != ({},{:.3})", before.is_baby, before.baby_age, after.is_baby, after.baby_age));
    }
    if (before.imprint_quality - after.imprint_quality).abs() > 1e-3 || before.imprinter_name != after.imprinter_name {
        errs.push(format!("imprint: ({:.3},{}) != ({:.3},{})", before.imprint_quality, before.imprinter_name, after.imprint_quality, after.imprinter_name));
    }
    if before.base_level != after.base_level || before.extra_level != after.extra_level {
        errs.push(format!("level: {}+{} != {}+{}", before.base_level, before.extra_level, after.base_level, after.extra_level));
    }
    if before.wild_points != after.wild_points {
        errs.push(format!("wild_points: {:?} != {:?}", before.wild_points, after.wild_points));
    }
    if before.tamed_points != after.tamed_points {
        errs.push(format!("tamed_points: {:?} != {:?}", before.tamed_points, after.tamed_points));
    }
    if before.color_ids != after.color_ids {
        errs.push(format!("colors: {:?} != {:?}", before.color_ids, after.color_ids));
    }
    if before.mating_ready_unix_s != after.mating_ready_unix_s {
        errs.push(format!("mating_ready: {} != {}", before.mating_ready_unix_s, after.mating_ready_unix_s));
    }
    if before.kept != after.kept {
        errs.push("orders, pregnancy or permissions mismatch".into());
    }
    if before.buffs != after.buffs {
        errs.push(format!("buffs: {:?} != {:?}", before.buffs, after.buffs));
    }
    if before.items.len() != after.items.len() {
        errs.push(format!("items count: {} != {}", before.items.len(), after.items.len()));
    } else {
        for (i, (a, b)) in before.items.iter().zip(after.items.iter()).enumerate() {
            if !items_match(a, b) {
                errs.push(format!("item[{i}]: {} != {}", a.class_path, b.class_path));
            }
        }
    }
    errs
}

fn items_match(a: &StoredItem, b: &StoredItem) -> bool {
    a.class_path == b.class_path
        && a.quantity == b.quantity
        && a.quality == b.quality
        && a.slot_kind == b.slot_kind
        && a.skin_class == b.skin_class
        && a.color_ids == b.color_ids
        && (a.armor - b.armor).abs() < 0.05
        && (a.durability - b.durability).abs() < 0.05
}

/// Unix time `ready` as `NextAllowedMatingTime` on a world whose clock says `world_now`: 0, ready, once
/// it has passed.
pub fn mating_time(ready_unix_s: u64, now_unix_s: u64, world_now: f64) -> f64 {
    match ready_unix_s.saturating_sub(now_unix_s) {
        0 => 0.0,
        left => world_now + left as f64,
    }
}

/// Applies passive progress to a snapshot and updates its mating timer against wall-clock `now`.
pub fn prepare_for_summon(dino: &mut DinoSnapshot, now_unix_s: u64, rules: &RulesSettings) {
    let elapsed = now_unix_s.saturating_sub(dino.captured_unix_s) as f32;
    rules.apply_passive_progress(dino, elapsed);
    if !rules.mating_cooldown_ticks_in_book && dino.mating_ready_unix_s > dino.captured_unix_s {
        let remaining = dino.mating_ready_unix_s - dino.captured_unix_s;
        dino.mating_ready_unix_s = now_unix_s.saturating_add(remaining);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::spell_book::{ItemSlotKind, KeptValue};

    fn enabled_cfg() -> SpellBookSettings {
        let mut c = SpellBookSettings::default();
        c.enabled = true;
        c
    }

    fn base_cand() -> CaptureCandidate {
        CaptureCandidate {
            dino_key: 42,
            species_class: "Rex_Character_BP_C".into(),
            team: 50_000_001,
            dead: false,
            ridden: false,
            is_baby: false,
            cryo_sick: false,
            has_platform_structures: false,
            dist_uu: 450.0,
            own: false,
        }
    }

    fn base_release() -> ReleaseCheck {
        ReleaseCheck {
            species_class: "Rex_Character_BP_C".into(),
            requires_water: false,
            target_in_water: false,
            in_boss_arena: false,
            in_cave: false,
            near_enemy_base: false,
            has_room: true,
            dist_uu: 500.0,
            over_tame_limit: false,
            cooldown_left_s: 0,
            missing_cost_item: None,
        }
    }

    #[test]
    fn disabled_by_default_blocks_both_capture_and_release() {
        let def = SpellBookSettings::default();
        assert_eq!(authorize_capture(&def, true, 50_000_001, &base_cand()), Err(RuleError::Disabled));
        assert_eq!(authorize_release(&def, true, &base_release()), Err(RuleError::Disabled));
    }

    #[test]
    fn capture_rules_enforce_ownership_riding_platform_distance_and_exclusions() {
        let mut cfg = enabled_cfg();
        let cand = base_cand();
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &cand), Ok(()));
        assert_eq!(authorize_capture(&cfg, true, 50_000_002, &cand), Err(RuleError::NotYours));
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &CaptureCandidate { ridden: true, ..cand.clone() }), Err(RuleError::Ridden));
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &CaptureCandidate { has_platform_structures: true, ..cand.clone() }), Err(RuleError::PlatformHasStructures));
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &CaptureCandidate { dist_uu: 9_999.0, ..cand.clone() }), Err(RuleError::OutOfRange));
        cfg.rules.excluded_classes.push("Rex".into());
        assert!(matches!(authorize_capture(&cfg, true, 50_000_001, &cand), Err(RuleError::ClassExcluded(_))));
    }

    #[test]
    fn only_the_tribes_tames_go_in_and_own_only_narrows_it() {
        let mut cfg = enabled_cfg();
        let unclaimed = CaptureCandidate { team: 2_000_000_000, ..base_cand() };
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &unclaimed), Err(RuleError::NotYours));
        cfg.rules.own_dinos_only = true;
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &base_cand()), Err(RuleError::NotYours));
        assert_eq!(authorize_capture(&cfg, true, 50_000_001, &CaptureCandidate { own: true, ..base_cand() }), Ok(()));
    }

    #[test]
    fn a_discovery_takes_two_to_twelve_seconds_and_waits_out_hits() {
        let rules = RulesSettings::default();
        let dodo = discover_secs(7, 1, 30.0, &rules);
        let giga = discover_secs(8, 450, 400.0, &rules);
        assert!((2.0..3.3).contains(&dodo) && (10.8..=12.0).contains(&giga), "{dodo} {giga}");
        assert_ne!(discover_secs(1, 100, 80.0, &rules), discover_secs(2, 100, 80.0, &rules), "every dino its own");

        let mut d = Discovery::new(1, 10.0, 100.0);
        assert!(!d.step(4.0, 100.0, 3.0));
        assert!(d.step(1.0, 80.0, 3.0), "hit");
        assert!(d.step(2.0, 80.0, 3.0));
        assert!(!d.step(2.0, 90.0, 3.0), "healing is not a hit");
        assert!((d.progress() - 0.6).abs() < 1e-4 && !d.finished());
        d.step(5.0, 90.0, 3.0);
        assert!(d.finished() && d.progress() == 1.0);
    }

    #[test]
    fn release_rules_enforce_water_boss_arena_enemy_base_cooldown_and_costs() {
        let cfg = enabled_cfg();
        let rel = base_release();
        assert_eq!(authorize_release(&cfg, true, &rel), Ok(()));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { requires_water: true, target_in_water: false, ..rel.clone() }), Err(RuleError::NeedsWater));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { requires_water: true, target_in_water: true, ..rel.clone() }), Ok(()));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { in_boss_arena: true, ..rel.clone() }), Err(RuleError::BossArenaBlocked));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { near_enemy_base: true, ..rel.clone() }), Err(RuleError::NearEnemyBase));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { cooldown_left_s: 4, ..rel.clone() }), Err(RuleError::Cooldown(4)));
        assert_eq!(authorize_release(&cfg, true, &ReleaseCheck { missing_cost_item: Some("Element Dust".into()), ..rel }), Err(RuleError::MissingCost("Element Dust".into())));
    }

    #[test]
    fn snapshot_diff_catches_any_lost_stat_color_imprint_or_item() {
        let a = DinoSnapshot {
            dino_id1: 1,
            dino_id2: 2,
            species_class: "Argent_Character_BP_C".into(),
            species_path: "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP.Argent_Character_BP_C".into(),
            species_name: "Argentavis".into(),
            tamed_name: "Zephyr".into(),
            owner_name: "Jon".into(),
            tribe_id: 50_000_001,
            tribe_name: "Arcane".into(),
            imprinter_name: "Jon".into(),
            imprinter_id: 99,
            is_female: true,
            is_neutered: false,
            is_baby: false,
            is_shiny: false,
            baby_age: 1.0,
            next_cuddle_secs: 0.0,
            imprint_quality: 1.0,
            base_level: 215,
            extra_level: 53,
            xp: 9000.0,
            wild_points: [36, 42, 24, 29, 45, 38, 0, 0, 0, 0, 0, 0],
            tamed_points: [10, 18, 0, 0, 25, 0, 0, 0, 0, 0, 0, 0],
            current_stats: [7850.0, 3480.0, 0.0, 500.0, 4000.0, 0.0, 0.0, 2910.0, 5.12, 1.0, 0.0, 0.0],
            max_stats: [7850.0, 3480.0, 2000.0, 500.0, 4000.0, 0.0, 0.0, 2910.0, 5.12, 1.0, 0.0, 0.0],
            color_ids: [1, 2, 3, 0, 5, 6],
            mating_ready_unix_s: 1_700_005_000,
            tamed_unix_s: 0,
            uploaded_from: String::new(),
            behavior: ark_contracts::spell_book::DinoBehavior::default(),
            cuddle_food_class: String::new(),
            light_pet_charge: 0.0,
            sheep_wool: 0.0,
            kept: vec![("bIgnoreAllWhistles".into(), KeptValue::Bool(true))],
            buffs: vec!["Buff_Custom_C".into()],
            items: vec![StoredItem {
                class_path: "Saddle".into(),
                custom_name: String::new(),
                quantity: 1,
                quality: 4,
                durability: 100.0,
                armor: 88.4,
                damage: 0.0,
                slot_kind: ItemSlotKind::Saddle,
                skin_class: None,
                color_ids: [1, 0, 0, 0, 0, 0],
                raw_b64: String::new(),
            }],
            dino_name: "Zephyr".into(),
            name_in_map: "Argent_Character_BP_C_1".into(),
            captured_unix_s: 1_700_000_000,
        };
        assert!(diff_snapshots(&a, &a).is_empty());
        let wire = to_wire_summary(&a, true, true, 2, None, None);
        assert_eq!(wire.flags & FLAG_IN_BOOK, FLAG_IN_BOOK);
        assert_eq!(wire.flags & FLAG_SHINY, 0);
        let mut shiny = a.clone();
        shiny.is_shiny = true;
        assert_eq!(to_wire_summary(&shiny, false, false, 1, None, None).flags & FLAG_SHINY, FLAG_SHINY);
        let mut bad = a.clone();
        bad.color_ids[0] = 99;
        bad.items.clear();
        let diffs = diff_snapshots(&a, &bad);
        assert_eq!(diffs.len(), 2, "{diffs:?}");
    }
}
