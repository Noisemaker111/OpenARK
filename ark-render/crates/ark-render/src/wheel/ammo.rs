//! The ammo wheel's list: which inventory stacks can load into the equipped weapon. Pure.
//!
//! ASE switches ammo by dragging an ammo item onto the weapon item: the ammo item lists the
//! weapon item classes it drops onto (`UPrimalItem::SupportDragOntoItemClasses`) and the weapon
//! it turns the gun into (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`); the weapon item's
//! `InitializeItem` then spawns that weapon (pdbscan, 2026-12-13). The loaded ammo is the equipped
//! weapon's `AShooterWeapon::WeaponAmmoItemTemplate`.
//!
//! The loaded type always gets a slice, even with none of it left in the inventory: a crossbow
//! on stone arrows with only tranq arrows in the bag (a taming loadout) is exactly when R cannot
//! reload and the wheel is the way out (Jon's game, 2026-12-14: `loaded: (none in inventory)`,
//! one tranq type, so the old list had one entry and R did nothing).

/// One inventory stack, as read from game memory.
#[derive(Clone, Debug, PartialEq)]
pub struct StackFacts {
    /// The `UPrimalItem*` itself (used to switch).
    pub item: usize,
    /// Its `UClass*` (stacks of one ammo type share it).
    pub class: usize,
    pub name: String,
    pub quantity: i32,
    /// `FTexture*` of its icon, 0 when not loaded.
    pub icon_res: usize,
    /// `SupportDragOntoItemClasses` contains the equipped weapon item's class.
    pub drops_onto_weapon: bool,
    /// It names a weapon to become (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`).
    pub has_ammo_weapon: bool,
}

/// The equipped weapon's loaded ammo type, read from its class defaults (it may have no stack).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadedAmmo {
    /// `WeaponAmmoItemTemplate` (`UClass*`), 0 for none.
    pub class: usize,
    /// The class default object's `DescriptiveNameBase`.
    pub name: String,
    /// `FTexture*` of the class default icon, 0 when not loaded.
    pub icon_res: usize,
}

/// One slice of the ammo wheel: every stack of one ammo type added together.
#[derive(Clone, Debug, PartialEq)]
pub struct AmmoOption {
    pub class: usize,
    /// First stack of this type; the switch drags this one onto the weapon.
    pub item: usize,
    pub name: String,
    pub count: i32,
    pub icon_res: usize,
    /// Loaded right now.
    pub loaded: bool,
}

/// Ammo types the weapon can switch to, in inventory order, with the loaded one marked.
/// The loaded type is always listed (first when the inventory has none of it, count 0), so the
/// wheel shows what is in the gun. Empty unless there is at least one other type to switch to.
pub fn build_options(stacks: &[StackFacts], loaded: &LoadedAmmo) -> Vec<AmmoOption> {
    let mut out: Vec<AmmoOption> = Vec::new();
    for s in stacks {
        if s.class == 0 || s.item == 0 || s.quantity <= 0 {
            continue;
        }
        let switchable = s.drops_onto_weapon && s.has_ammo_weapon;
        let is_loaded = s.class == loaded.class;
        if !switchable && !is_loaded {
            continue;
        }
        if let Some(o) = out.iter_mut().find(|o| o.class == s.class) {
            o.count = o.count.saturating_add(s.quantity);
            if o.icon_res == 0 {
                o.icon_res = s.icon_res;
            }
            continue;
        }
        out.push(AmmoOption {
            class: s.class,
            item: s.item,
            name: display_name(&s.name),
            count: s.quantity,
            icon_res: s.icon_res,
            loaded: is_loaded,
        });
    }
    if loaded.class != 0 && !out.iter().any(|o| o.loaded) {
        let none_left = AmmoOption {
            class: loaded.class,
            item: 0,
            name: display_name(&loaded.name),
            count: 0,
            icon_res: loaded.icon_res,
            loaded: true,
        };
        out.insert(0, none_left);
    }
    if out.iter().any(|o| !o.loaded) && out.len() >= 2 { out } else { Vec::new() }
}

fn display_name(name: &str) -> String {
    if name.trim().is_empty() { "Ammo".into() } else { name.trim().to_string() }
}

/// `1234` -> `"x1,234"`, as ARK shows stack counts.
pub fn format_count(n: i32) -> String {
    let digits = n.max(0).to_string();
    let mut out = String::with_capacity(digits.len() + 4);
    out.push('x');
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(item: usize, class: usize, name: &str, qty: i32, drops: bool) -> StackFacts {
        StackFacts {
            item,
            class,
            name: name.into(),
            quantity: qty,
            icon_res: 0,
            drops_onto_weapon: drops,
            has_ammo_weapon: drops,
        }
    }

    fn loaded(class: usize, name: &str) -> LoadedAmmo {
        LoadedAmmo { class, name: name.into(), icon_res: 0 }
    }

    #[test]
    fn crossbow_lists_each_arrow_type_once_with_summed_counts() {
        let stacks = vec![
            stack(1, 10, "Stone Arrow", 40, true),
            stack(2, 20, "Tranquilizer Arrow", 12, true),
            stack(3, 99, "Thatch", 100, false),
            stack(4, 10, "Stone Arrow", 60, true),
            stack(5, 30, "Flame Arrow", 0, true),
        ];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        assert_eq!(o.len(), 2);
        assert_eq!((o[0].name.as_str(), o[0].count, o[0].item, o[0].loaded), ("Stone Arrow", 100, 1, true));
        assert_eq!((o[1].name.as_str(), o[1].count, o[1].loaded), ("Tranquilizer Arrow", 12, false));
    }

    #[test]
    fn a_single_ammo_type_gives_no_wheel() {
        let stacks = vec![stack(1, 10, "Simple Bullet", 50, false), stack(2, 99, "Stone", 3, false)];
        assert!(build_options(&stacks, &loaded(10, "Simple Bullet")).is_empty(), "only the loaded type: R stays plain reload");
        assert!(build_options(&[], &loaded(10, "Simple Bullet")).is_empty(), "nothing at all to load");
        let one_alt = vec![stack(1, 20, "Tranq", 5, true)];
        assert!(build_options(&one_alt, &LoadedAmmo::default()).is_empty(), "unknown loaded type and one stack: no choice");
    }

    /// Jon's game, 2026-12-14 (`wheel:status`): `in hand: Crossbow | loaded: (none in inventory) |
    /// clip 0 | ammo types: []`. The crossbow is on stone arrows, the bag holds only tranq arrows
    /// (a taming loadout), so R has nothing to reload and the wheel must offer the tranqs.
    #[test]
    fn empty_crossbow_with_only_tranq_arrows_offers_the_tranqs() {
        let stacks = vec![
            stack(1, 0x7A10, "Tranquilizer Arrow", 37, true),
            stack(2, 0x9900, "Raw Meat", 4, false),
            stack(3, 0x7A10, "Tranquilizer Arrow", 100, true),
        ];
        let o = build_options(&stacks, &loaded(0x7A00, "Stone Arrow"));
        assert_eq!(o.len(), 2, "{o:?}");
        assert_eq!((o[0].name.as_str(), o[0].count, o[0].loaded, o[0].item), ("Stone Arrow", 0, true, 0), "loaded type first, none left");
        assert_eq!((o[1].name.as_str(), o[1].count, o[1].loaded, o[1].item), ("Tranquilizer Arrow", 137, false, 1));
    }

    /// The longneck on simple rifle ammo with only tranq darts in the bag: the same case.
    #[test]
    fn empty_longneck_with_only_tranq_darts_offers_the_darts() {
        let stacks = vec![stack(7, 0x5D20, "Tranquilizer Dart", 25, true)];
        let o = build_options(&stacks, &loaded(0x5D10, "Simple Rifle Ammo"));
        let names: Vec<(&str, i32, bool)> = o.iter().map(|x| (x.name.as_str(), x.count, x.loaded)).collect();
        assert_eq!(names, vec![("Simple Rifle Ammo", 0, true), ("Tranquilizer Dart", 25, false)]);
    }

    #[test]
    fn loaded_type_shows_even_when_it_cannot_be_dragged() {
        let stacks = vec![stack(1, 10, "Stone Arrow", 7, false), stack(2, 20, "Tranq Arrow", 3, true)];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        assert_eq!(o.len(), 2);
        assert!(o[0].loaded && !o[1].loaded);
        // Out of the loaded type with two other types: the loaded one still leads the wheel.
        let stacks = vec![stack(2, 20, "Tranq Arrow", 3, true), stack(3, 30, "Metal Arrow", 9, true)];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        let names: Vec<&str> = o.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, vec!["Stone Arrow", "Tranq Arrow", "Metal Arrow"]);
        assert_eq!(o.iter().filter(|x| x.loaded).count(), 1);
    }

    #[test]
    fn blank_names_and_null_pointers_are_handled() {
        let stacks = vec![stack(0, 10, "x", 1, true), stack(1, 0, "x", 1, true), stack(2, 10, "  ", 1, true), stack(3, 20, "B", 1, true)];
        let o = build_options(&stacks, &LoadedAmmo::default());
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].name, "Ammo");
        let o = build_options(&[stack(3, 20, "B", 1, true)], &loaded(10, " "));
        assert_eq!(o[0].name, "Ammo", "blank class default name");
    }

    #[test]
    fn counts_format_like_ark() {
        assert_eq!(format_count(7), "x7");
        assert_eq!(format_count(100), "x100");
        assert_eq!(format_count(1234), "x1,234");
        assert_eq!(format_count(1_000_000), "x1,000,000");
        assert_eq!(format_count(-5), "x0");
    }
}
