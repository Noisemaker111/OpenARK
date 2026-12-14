//! Stacked work structures (Jon, Dec 14): placing a second identical work structure onto one the
//! same tribe already has (mortar and pestle, refining and industrial forge, smithy, fabricator,
//! cooking pot, industrial cooker, industrial grill, chemistry bench, preserving bin, campfire,
//! grinder, beds and sleeping bags, ...) merges it into that one actor instead of spawning a
//! second. A stack of N (at most `MAX_STACK`) does the work of N structures through the field ARK
//! already uses for that work, so it is stock behavior done N times as fast, never a skipped step:
//! - crafting, smelting and cooking: `UPrimalInventoryComponent::CraftingItemSpeed` x N. ARK's
//!   `UPrimalInventoryComponent::GetCraftingSpeed` returns it for a structure and
//!   `UPrimalItem::GetTimeToCraftBlueprint` divides the blueprint time by it. Forges, pots, grills,
//!   campfires and preserving bins smelt and cook by auto-crafting, so they go through it too;
//! - fuel: `APrimalStructureItemContainer::FuelConsumptionIntervalsMultiplier` / N (N forges burn
//!   N forges' fuel);
//! - beds: `APrimalStructureBed::UseCooldownTime` / N.
//!
//! Spoiling multipliers (preserving bin) stay as they are: N bins don't keep one item fresh N
//! times longer. A placement onto a full stack places a separate structure, as stock.
//!
//! The count shows on the structure (`BoxName` through ARK's `NetUpdateBoxName`; beds `BedName`):
//! "x5", after any name the player gave it. That name is the count's home: ARK saves it with the
//! structure, so it survives a restart, a seamless handover (save, then a new server loads it) and
//! a backup restore, and the rates (never saved: they load as stock) are put back on load. ARK
//! gives a structure a new `StructureID` every load (measured: 615583443 -> 84947258), so the map's
//! `structure-stacks.kv` only bridges a hot reload (same process, same ids, rates already applied)
//! and vouches for names a player can type: a bed or renamable box counts as a stack after a load
//! only when the file has a stack of that class and size at that spot, so naming a bed "x5" never
//! makes items. Picking up or demolishing a stack gives back the other N-1 structure items on top
//! of what ARK gives for the last one, so nothing is lost.

/// Most structures one stack holds (Jon: "up to 10").
pub const MAX_STACK: u32 = 10;
/// Every stack this server knows, one line each (see `parse_saved`), in the map's state dir.
pub const STACKS_KV: &str = "structure-stacks.kv";
/// A placement joins a stack when it lands within this many cm sideways of the stack's origin
/// (ARK moves a placed structure up to ~45 cm from the requested spot, so aim is never exact)...
pub const MERGE_RADIUS: f32 = 100.0;
/// ...and no more than this far below or above it (placed onto it: the ghost sits on top).
pub const MERGE_BELOW: f32 = 60.0;
pub const MERGE_ABOVE: f32 = 400.0;
/// A merge request farther than this from the placing survivor is placed by ARK instead (ARK's
/// own placement range check then decides).
pub const MAX_REACH: f32 = 2500.0;
/// `APrimalStructure::TryMultiUse` use indices (Win64 `0x94f903`): 201 demolishes (tribe log),
/// 203 picks up (`PickupStructure`; ARK allows it only shortly after placement). 202 repairs.
pub const USE_DEMOLISH: i32 = 201;
pub const USE_PICKUP: i32 = 203;

/// Whether a placement at `build` lands onto a structure whose origin is `existing`.
pub fn onto(existing: [f32; 3], build: [f32; 3]) -> bool {
    let (dx, dy, dz) = (build[0] - existing[0], build[1] - existing[1], build[2] - existing[2]);
    dx * dx + dy * dy <= MERGE_RADIUS * MERGE_RADIUS && (-MERGE_BELOW..=MERGE_ABOVE).contains(&dz)
}

/// One structure a placement could join: the same class and team as what is being placed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub actor: usize,
    pub at: [f32; 3],
    pub count: u32,
}

/// The stack a placement at `build` joins: the nearest candidate it lands onto that still has
/// room. `None` places a separate structure (nothing there, or every stack there is full).
pub fn merge_target(cands: &[Candidate], build: [f32; 3]) -> Option<usize> {
    let d2 = |c: &Candidate| (0..2).map(|i| (c.at[i] - build[i]).powi(2)).sum::<f32>();
    cands
        .iter()
        .filter(|c| c.count < MAX_STACK && onto(c.at, build))
        .min_by(|a, b| d2(a).total_cmp(&d2(b)))
        .map(|c| c.actor)
}

/// One stack: how many structures it holds and the rates one of them had before it stacked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stack {
    pub count: u32,
    pub base: Rates,
}

/// A stack as `structure-stacks.kv` keeps it: `<StructureID> <count> <crafting speed> <fuel
/// interval> <bed cooldown> <x> <y> <z> <class>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub id: u32,
    pub stack: Stack,
    pub at: [f32; 3],
    pub class: String,
}

/// Reads `structure-stacks.kv`. Only real stacks (2..=MAX_STACK) with sane rates count.
pub fn parse_saved(raw: &str) -> Vec<Saved> {
    raw.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [id, n, speed, fuel, cooldown, x, y, z, class] = f.as_slice() else { return None };
            let (id, count) = (id.parse::<u32>().ok()?, n.parse::<u32>().ok()?);
            let base = Rates { crafting_speed: speed.parse().ok()?, fuel_interval: fuel.parse().ok()?, bed_cooldown: cooldown.parse().ok()? };
            let at = [x.parse::<f32>().ok()?, y.parse::<f32>().ok()?, z.parse::<f32>().ok()?];
            let ok = id != 0 && (2..=MAX_STACK).contains(&count) && base.sane() && at.iter().all(|v| v.is_finite());
            ok.then(|| Saved { id, stack: Stack { count, base }, at, class: class.to_string() })
        })
        .collect()
}

pub fn format_saved(saved: &[Saved]) -> String {
    saved
        .iter()
        .filter(|s| s.stack.count >= 2)
        .map(|s| {
            let (b, a) = (s.stack.base, s.at);
            format!("{} {} {} {} {} {:.0} {:.0} {:.0} {}\n", s.id, s.stack.count, b.crafting_speed, b.fuel_interval, b.bed_cooldown, a[0], a[1], a[2], s.class)
        })
        .collect()
}

/// A loaded structure with a name a player can type counts as a stack of `count` only when the
/// file has a stack of that class and size within this many cm of it.
pub const VOUCH_RADIUS: f32 = 100.0;

fn near(a: [f32; 3], b: [f32; 3]) -> bool {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>() <= VOUCH_RADIUS * VOUCH_RADIUS
}

/// The file entry for a stack of `class` and `count` at `at` (it vouches for a loaded name).
pub fn vouching(saved: &[Saved], class: &str, at: [f32; 3], count: u32) -> Option<usize> {
    saved.iter().position(|s| s.class == class && s.stack.count == count && near(s.at, at))
}

/// The file entry for a structure kept over a hot reload: same `StructureID`, class and spot.
pub fn kept(saved: &[Saved], id: u32, class: &str, at: [f32; 3]) -> Option<usize> {
    saved.iter().position(|s| s.id == id && s.class == class && near(s.at, at))
}

/// The stack size a name this module wrote shows ("x5", "Home x5"), `None` for any other name.
pub fn label_count(name: &str) -> Option<u32> {
    let t = name.trim_end();
    if base_name(t).len() == t.len() {
        return None;
    }
    let n = t.rsplit('x').next()?.parse::<u32>().ok()?;
    (2..=MAX_STACK).contains(&n).then_some(n)
}

/// The player's own name for the structure, without a count this module added ("x5" or "Base x5").
pub fn base_name(current: &str) -> &str {
    let t = current.trim_end();
    let Some(pos) = t.rfind('x') else { return t };
    let digits = &t[pos + 1..];
    let before = &t[..pos];
    if digits.is_empty() || digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return t;
    }
    if before.is_empty() {
        ""
    } else if let Some(b) = before.strip_suffix(' ') {
        b.trim_end()
    } else {
        t
    }
}

/// The name a stack of `n` shows: the player's name (if any) then "x<n>"; a single shows just its name.
pub fn label(current: &str, n: u32) -> String {
    let base = base_name(current);
    match (n, base.is_empty()) {
        (0 | 1, _) => base.to_string(),
        (_, true) => format!("x{n}"),
        (_, false) => format!("{base} x{n}"),
    }
}

/// The work rates of one structure (its class defaults) and of a stack of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    /// `UPrimalInventoryComponent::CraftingItemSpeed`.
    pub crafting_speed: f32,
    /// `APrimalStructureItemContainer::FuelConsumptionIntervalsMultiplier`.
    pub fuel_interval: f32,
    /// `APrimalStructureBed::UseCooldownTime`.
    pub bed_cooldown: f32,
}

impl Rates {
    /// Finite, and positive where ARK divides by it.
    pub fn sane(&self) -> bool {
        self.crafting_speed.is_finite()
            && self.crafting_speed > 0.0
            && self.fuel_interval.is_finite()
            && self.fuel_interval > 0.0
            && self.bed_cooldown.is_finite()
            && self.bed_cooldown >= 0.0
    }
}

/// A stack of `n` works `n` times as fast: crafting speed x n, fuel interval and bed cooldown / n.
pub fn scale(base: Rates, n: u32) -> Rates {
    let n = n.clamp(1, MAX_STACK) as f32;
    Rates { crafting_speed: base.crafting_speed * n, fuel_interval: base.fuel_interval / n, bed_cooldown: base.bed_cooldown / n }
}

/// Which structures stack: beds, and any structure whose inventory crafts (by hand, a craft
/// queue, or auto-crafting as forges, pots and grills do). Plain storage never stacks.
pub fn stackable(is_bed: bool, crafts: bool) -> bool {
    is_bed || crafts
}

/// How many structure items a pickup or demolish of a stack of `n` gives on top of ARK's own.
pub fn give_back(n: u32) -> i32 {
    n.saturating_sub(1).min(MAX_STACK) as i32
}

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placing_onto_a_structure_merges_and_beside_it_does_not() {
        let m = [1000.0, 2000.0, 300.0];
        assert!(onto(m, m), "same spot");
        assert!(onto(m, [1030.0, 2030.0, 350.0]), "on top, a little off-center");
        assert!(onto(m, [1039.0, 1977.0, 340.0]), "ARK moved the first one 45 cm from where it was asked");
        assert!(!onto(m, [1120.0, 2000.0, 300.0]), "one placed beside it (120 cm) stays separate");
        assert!(!onto(m, [1000.0, 2000.0, 900.0]), "a floor above");
        assert!(!onto(m, [1000.0, 2000.0, 200.0]), "below it");
    }

    #[test]
    fn a_placement_joins_the_nearest_stack_with_room_and_an_eleventh_stands_alone() {
        let at = [0.0, 0.0, 0.0];
        let c = |actor, x: f32, count| Candidate { actor, at: [x, 0.0, 0.0], count };
        assert_eq!(merge_target(&[c(1, 40.0, 1), c(2, 10.0, 3)], at), Some(2));
        assert_eq!(merge_target(&[c(1, 150.0, 1)], at), None);
        assert_eq!(merge_target(&[c(1, 0.0, MAX_STACK)], at), None, "full: the 11th is placed separately");
        assert_eq!(merge_target(&[c(1, 0.0, MAX_STACK), c(2, 5.0, 1)], at), Some(2), "the 12th joins the 11th");
        assert_eq!(merge_target(&[c(1, 500.0, 1)], at), None);
        assert_eq!(merge_target(&[], at), None);
    }

    #[test]
    fn stack_file_round_trips_and_ignores_garbage() {
        let raw = "12 5 1 1 0 -11746 3012 21937 Forge_C\n7 10 12 2 0 0 0 0 IndustrialCookingPot_C\n44 3 1 1 300 5 6 7 SimpleBed_C\n\
                   bad line\n9 1 1 1 0 0 0 0 Forge_C\n0 4 1 1 0 0 0 0 Forge_C\n8 11 1 1 0 0 0 0 Forge_C\n3 2\n\
                   5 2 0 1 0 0 0 0 Forge_C\n6 2 1 NaN 0 0 0 0 Forge_C\n";
        let s = parse_saved(raw);
        let r = |crafting_speed, fuel_interval, bed_cooldown| Rates { crafting_speed, fuel_interval, bed_cooldown };
        assert_eq!(s.iter().map(|x| (x.id, x.stack.count)).collect::<Vec<_>>(), vec![(12, 5), (7, 10), (44, 3)]);
        assert_eq!(s[1].stack.base, r(12.0, 2.0, 0.0), "a template default (the cooker's 12) is kept, not assumed 1");
        assert_eq!(s[0].at, [-11746.0, 3012.0, 21937.0]);
        assert_eq!(s[2].class, "SimpleBed_C");
        assert_eq!(parse_saved(&format_saved(&s)), s);
        let odd = vec![Saved { id: 1, stack: Stack { count: 2, base: r(0.3, 0.15, 12.5) }, at: [1.0, 2.0, 3.0], class: "Forge_C".into() }];
        assert_eq!(parse_saved(&format_saved(&odd)), odd, "fractional rates survive the file");
    }

    #[test]
    fn a_name_counts_only_when_this_module_wrote_it_and_a_typed_one_needs_the_file() {
        assert_eq!(label_count("x5"), Some(5));
        assert_eq!(label_count("Home x10"), Some(10));
        assert_eq!(label_count("x1"), None);
        assert_eq!(label_count("x11"), None, "past the cap: not ours");
        assert_eq!(label_count("Max"), None);
        assert_eq!(label_count("Fox12"), None);
        assert_eq!(label_count(""), None);
        let saved = parse_saved("1 3 1 1 300 100 200 300 SimpleBed_C\n");
        assert!(vouching(&saved, "SimpleBed_C", [130.0, 220.0, 300.0], 3).is_some(), "the bed this server stacked");
        assert!(vouching(&saved, "SimpleBed_C", [130.0, 220.0, 300.0], 5).is_none(), "renamed to a bigger stack");
        assert!(vouching(&saved, "SimpleBed_C", [900.0, 200.0, 300.0], 3).is_none(), "a bed elsewhere named x3");
        assert!(vouching(&saved, "ModernBed_C", [100.0, 200.0, 300.0], 3).is_none());
        let id = saved[0].id;
        assert!(kept(&saved, id, &saved[0].class, saved[0].at).is_some(), "the same structure over a hot reload");
        assert!(kept(&saved, id, &saved[0].class, [9000.0, 0.0, 0.0]).is_none(), "a reused id elsewhere is not it");
    }

    #[test]
    fn the_label_keeps_the_players_name_and_replaces_only_our_count() {
        assert_eq!(label("", 5), "x5");
        assert_eq!(label("x5", 6), "x6");
        assert_eq!(label("Home", 3), "Home x3");
        assert_eq!(label("Home x3", 10), "Home x10");
        assert_eq!(label("Home x3", 1), "Home");
        assert_eq!(label("Box", 2), "Box x2");
        assert_eq!(label("Max", 2), "Max x2", "a name ending in x is the player's");
        assert_eq!(label("Fox12", 2), "Fox12 x2");
        assert_eq!(label("Bed x123", 2), "Bed x123 x2", "x123 is not a count we write");
    }

    #[test]
    fn a_stack_works_n_times_as_fast_through_arks_own_fields() {
        let forge = Rates { crafting_speed: 1.0, fuel_interval: 1.0, bed_cooldown: 0.0 };
        assert_eq!(scale(forge, 5), Rates { crafting_speed: 5.0, fuel_interval: 0.2, bed_cooldown: 0.0 });
        let cooker = Rates { crafting_speed: 12.0, fuel_interval: 2.0, bed_cooldown: 0.0 };
        assert_eq!(scale(cooker, 2).crafting_speed, 24.0, "scales the class default, not 1.0");
        let bed = Rates { crafting_speed: 1.0, fuel_interval: 1.0, bed_cooldown: 300.0 };
        assert_eq!(scale(bed, 10).bed_cooldown, 30.0);
        assert_eq!(scale(bed, 50).bed_cooldown, 30.0, "never past the cap");
        assert_eq!(scale(bed, 0), bed);
    }

    #[test]
    fn only_work_structures_stack_and_every_item_comes_back() {
        assert!(stackable(true, false));
        assert!(stackable(false, true));
        assert!(!stackable(false, false), "storage boxes never merge");
        assert_eq!(give_back(5), 4, "ARK gives the 5th");
        assert_eq!(give_back(1), 0);
        assert_eq!(give_back(0), 0);
    }
}
